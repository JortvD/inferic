use prost::Message;
use tonic::{Request, client::Grpc, codec::CompressionEncoding, codegen::http::uri::PathAndQuery};
use tonic_prost::ProstCodec;

use crate::{Error, client::PRICING, transport::channel, wire::*};

#[derive(Debug)]
pub(crate) struct Price {
    pub region: String,
    pub platform: String,
    pub gpu: String,
    pub microusd: u64,
}

fn gpu_hour(currency: &str, unit: &str) -> bool {
    currency.eq_ignore_ascii_case("usd") && unit.eq_ignore_ascii_case("GPU hour")
}

async fn pages<I, T>(path: &'static str, request: impl Fn(String) -> I) -> Result<Vec<T>, Error>
where
    I: Message + Send + Sync + 'static,
    T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
{
    let mut grpc = Grpc::new(channel(PRICING)?).accept_compressed(CompressionEncoding::Gzip);
    let mut cursor = String::new();
    let mut results = Vec::new();
    for _ in 0..100 {
        let mut request = Request::new(request(cursor));
        request.set_timeout(std::time::Duration::from_secs(12));
        grpc.ready().await.map_err(|_| Error::Unavailable)?;
        let page: tonic::Response<Page<T>> = grpc
            .unary(
                request,
                PathAndQuery::from_static(path),
                ProstCodec::default(),
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        let page = page.into_inner();
        results.extend(page.items);
        cursor = page.next_page_token;
        if cursor.is_empty() {
            return Ok(results);
        }
    }
    Err(Error::Unavailable)
}

pub(crate) async fn current() -> Result<Vec<Price>, Error> {
    let rows: Vec<SpotPrice> = pages(
        "/nebius.billing.v1alpha1.SpotPriceService/List",
        |page_token| List {
            parent_id: String::new(),
            page_size: 100,
            page_token,
        },
    )
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let price = row.price?;
            if !gpu_hour(&price.currency, &price.unit_title) {
                return None;
            }
            Some(Price {
                region: row.region,
                platform: row.compute_instance?.platform,
                gpu: row.title,
                microusd: price_microusd(&price.value)?,
            })
        })
        .collect())
}

fn price_microusd(price: &str) -> Option<u64> {
    let (whole, fraction) = price.split_once('.').unwrap_or((price, ""));
    if fraction.len() > 6
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.parse::<u64>().ok()?.checked_mul(1_000_000)?;
    if fraction.is_empty() {
        return Some(whole);
    }
    whole.checked_add(fraction.parse::<u64>().ok()? * 10_u64.pow(6 - fraction.len() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_spot_prices_without_rounding_them_below_the_cap() {
        assert_eq!(price_microusd("1.500001"), Some(1_500_001));
        assert_eq!(price_microusd("0.15"), Some(150_000));
        assert_eq!(price_microusd("3"), Some(3_000_000));
        assert_eq!(price_microusd("1.5000001"), None);
        assert_eq!(price_microusd("-1.2"), None);
    }

    #[tokio::test]
    #[ignore = "read-only live check of Nebius public pricing"]
    async fn public_spot_prices_decode() {
        let prices = current().await.expect("public Nebius price response");
        assert!(
            prices
                .iter()
                .any(|price| price.region.starts_with("eu-") && price.microusd > 0)
        );
    }
}
