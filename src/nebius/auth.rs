use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::provider::Error;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub service_account_id: String,
    pub public_key_id: String,
    pub private_key: String,
}

impl Drop for Credentials {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.private_key.zeroize();
    }
}

#[derive(Deserialize)]
struct CredentialsFile {
    #[serde(rename = "subject-credentials")]
    subject: Subject,
}

#[derive(Deserialize)]
struct Subject {
    #[serde(default, rename = "type")]
    kind: String,
    alg: String,
    #[serde(rename = "private-key")]
    private_key: String,
    kid: String,
    iss: String,
    sub: String,
}

impl Credentials {
    pub fn from_file(text: &str) -> Result<Self, Error> {
        if text.len() > 32 * 1024 {
            return Err(Error::Invalid);
        }
        let file: CredentialsFile = serde_json::from_str(text).map_err(|_| Error::Invalid)?;
        let subject = file.subject;
        let credentials = Self {
            service_account_id: subject.iss,
            public_key_id: subject.kid,
            private_key: subject.private_key,
        };
        if (!subject.kind.is_empty() && subject.kind != "JWT")
            || subject.alg != "RS256"
            || credentials.service_account_id != subject.sub
        {
            return Err(Error::Invalid);
        }
        credentials.validate()?;
        Ok(credentials)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if !id_has_prefix(&self.service_account_id, "serviceaccount-")
            || !id_has_prefix(&self.public_key_id, "publickey-")
        {
            return Err(Error::Invalid);
        }
        EncodingKey::from_rsa_pem(self.private_key.as_bytes()).map_err(|_| Error::Invalid)?;
        Ok(())
    }
}

pub fn id_has_prefix(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        (1..=96).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
    })
}

pub struct Auth {
    pub credentials: Credentials,
    pub token: Mutex<Option<Token>>,
}

pub struct Token {
    value: Zeroizing<String>,
    expires: i64,
}

#[derive(Serialize)]
struct Claim<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: &'static str,
    iat: i64,
    exp: i64,
}

#[derive(Deserialize)]
struct Exchange {
    access_token: String,
    expires_in: i64,
}

impl Credentials {
    fn assertion(&self, now: i64) -> Result<Zeroizing<String>, Error> {
        let account = &self.service_account_id;
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.public_key_id.clone());
        let signer =
            EncodingKey::from_rsa_pem(self.private_key.as_bytes()).map_err(|_| Error::Invalid)?;
        encode(
            &header,
            &Claim {
                iss: account,
                sub: account,
                aud: "token-service.iam.new.nebiuscloud.net",
                iat: now,
                exp: now + 60,
            },
            &signer,
        )
        .map(Zeroizing::new)
        .map_err(|_| Error::Invalid)
    }
}

impl Auth {
    pub async fn bearer(&self, http: &reqwest::Client) -> Result<Zeroizing<String>, Error> {
        let mut cached = self.token.lock().await;
        let now = OffsetDateTime::now_utc().unix_timestamp();
        if let Some(token) = cached.as_ref().filter(|token| token.expires > now + 60) {
            return Ok(token.value.clone());
        }
        let jwt = self.credentials.assertion(now)?;
        let response = http
            .post("https://auth.eu.nebius.com/oauth2/token/exchange")
            .form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                (
                    "requested_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
                ("subject_token_type", "urn:ietf:params:oauth:token-type:jwt"),
                ("subject_token", jwt.as_str()),
            ])
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if matches!(response.status().as_u16(), 400 | 401 | 403) {
            return Err(Error::CredentialsRejected);
        }
        let exchange = response
            .error_for_status()
            .map_err(|_| Error::Unavailable)?
            .json::<Exchange>()
            .await
            .map_err(|_| Error::Unavailable)?;
        let value = Zeroizing::new(exchange.access_token);
        *cached = Some(Token {
            value: value.clone(),
            expires: now.saturating_add(exchange.expires_in),
        });
        Ok(value)
    }
}

pub fn generate_key_pair() -> Result<(String, Zeroizing<String>), Error> {
    use rsa::{
        RsaPrivateKey,
        pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding},
        rand_core::OsRng,
    };

    let key = RsaPrivateKey::new(&mut OsRng, 4096).map_err(|_| Error::Unavailable)?;
    let public = key
        .to_public_key()
        .to_public_key_pem(LineEnding::LF)
        .map_err(|_| Error::Unavailable)?;
    let private = key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|_| Error::Unavailable)?;
    Ok((public, private))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{DecodingKey, Validation, decode};
    use rsa::{
        RsaPrivateKey,
        pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding},
        rand_core::OsRng,
    };

    #[test]
    fn signed_assertion_matches_the_nebius_sdk_claims() {
        let key = RsaPrivateKey::new(&mut OsRng, 2048).expect("test RSA key");
        let credentials = Credentials {
            service_account_id: "serviceaccount-example".into(),
            public_key_id: "publickey-example".into(),
            private_key: key.to_pkcs8_pem(LineEnding::LF).expect("PKCS8").to_string(),
        };
        let public = key
            .to_public_key()
            .to_public_key_pem(LineEnding::LF)
            .expect("public PEM");
        let verifier = DecodingKey::from_rsa_pem(public.as_bytes()).expect("RSA verifier");
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let assertion = credentials.assertion(now).expect("signed assertion");
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&["token-service.iam.new.nebiuscloud.net"]);
        validation.set_required_spec_claims(&["aud", "exp", "iss", "sub"]);
        let decoded = decode::<serde_json::Value>(&assertion, &verifier, &validation)
            .expect("valid service account assertion");
        assert_eq!(decoded.header.kid.as_deref(), Some("publickey-example"));
        assert_eq!(decoded.claims["iss"], "serviceaccount-example");
        assert_eq!(decoded.claims["sub"], "serviceaccount-example");
        assert_eq!(decoded.claims["iat"], now);
        assert_eq!(decoded.claims["exp"], now + 60);
    }
}
