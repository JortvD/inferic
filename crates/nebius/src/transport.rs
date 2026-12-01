use crate::{
    Error, Nebius,
    diagnostics::{CREATE_BUCKET, CREATE_POLICY, CREATE_VM, Diagnostic, safe_reference},
    wire::{Id, List, Name, Operation, Page},
};
use prost::Message;
use std::time::Duration;
use tonic::{
    Code, Request as GrpcRequest,
    client::Grpc,
    codec::CompressionEncoding,
    codegen::http::uri::PathAndQuery,
    transport::{Channel, ClientTlsConfig, Endpoint},
};
use tonic_prost::ProstCodec;
use uuid::Uuid;

impl Nebius {
    pub(crate) async fn rpc<I, O>(
        &self,
        channel: &Channel,
        path: &'static str,
        input: I,
        key: Option<Uuid>,
    ) -> Result<O, Error>
    where
        I: Message + Send + Sync + 'static,
        O: Message + Default + Send + Sync + 'static,
    {
        let mut request = GrpcRequest::new(input);
        request.set_timeout(Duration::from_secs(12));
        let bearer = self.auth.bearer(&self.http).await?;
        let mut value = format!("Bearer {}", bearer.as_str())
            .parse::<tonic::metadata::MetadataValue<_>>()
            .map_err(|_| Error::Access)?;
        value.set_sensitive(true);
        request.metadata_mut().insert("authorization", value);
        if let Some(key) = key {
            request.metadata_mut().insert(
                "x-idempotency-key",
                key.to_string().parse().map_err(|_| Error::Invalid)?,
            );
        }
        let mut client = Grpc::new(channel.clone()).accept_compressed(CompressionEncoding::Gzip);
        let stage = match path {
            "/nebius.compute.v1.InstanceService/Create" => CREATE_VM,
            "/nebius.billing.v1.PricingPolicyService/Create" => CREATE_POLICY,
            "/nebius.storage.v1.BucketService/Create" => CREATE_BUCKET,
            "/nebius.storage.v1.BucketService/GetByName" => "Object Storage bucket lookup",
            "/nebius.common.v1.OperationService/Get" => "operation lookup",
            "/nebius.compute.v1.InstanceService/Get" => "VM lookup by ID",
            "/nebius.compute.v1.InstanceService/GetByName" => "VM lookup by name",
            "/nebius.compute.v1.InstanceService/Delete" => "VM deletion",
            "/nebius.compute.v1.DiskService/Delete" => "boot disk deletion",
            "/nebius.billing.v1.PricingPolicyService/Delete" => "spot pricing policy deletion",
            "/nebius.iam.v2.ProjectService/Get" => "project lookup",
            "/nebius.iam.v2.ProjectService/List" => "project discovery",
            "/nebius.vpc.v1.SubnetService/List" => "subnet discovery",
            "/nebius.compute.v1.PlatformService/List" => "platform discovery",
            "/nebius.compute.v1.ImageService/ListPublic" => "public image lookup",
            _ => path,
        };
        client.ready().await.map_err(|_| {
            Error::from(Diagnostic::rpc(
                stage,
                tonic::Status::unavailable("transport unavailable"),
            ))
        })?;
        client
            .unary(
                request,
                PathAndQuery::from_static(path),
                ProstCodec::default(),
            )
            .await
            .map(tonic::Response::into_inner)
            .map_err(|status| {
                if status.code() == Code::NotFound
                    && (path.ends_with("/GetByName")
                        || path.ends_with("/Delete")
                        || path == "/nebius.compute.v1.InstanceService/Get")
                {
                    return Error::Missing;
                }
                Diagnostic::rpc(stage, status).into()
            })
    }

    pub(crate) async fn list<T>(
        &self,
        channel: &Channel,
        path: &'static str,
        parent_id: &str,
    ) -> Result<Vec<T>, Error>
    where
        T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
    {
        self.list_pages(channel, path, |page_token| List {
            parent_id: parent_id.to_owned(),
            page_size: 100,
            page_token,
        })
        .await
    }

    pub(crate) async fn list_pages<I, T>(
        &self,
        channel: &Channel,
        path: &'static str,
        request: impl Fn(String) -> I,
    ) -> Result<Vec<T>, Error>
    where
        I: Message + Send + Sync + 'static,
        T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
    {
        let mut page_token = String::new();
        let mut results = Vec::new();
        for _ in 0..100 {
            let page: Page<T> = self.rpc(channel, path, request(page_token), None).await?;
            results.extend(page.items);
            page_token = page.next_page_token;
            if page_token.is_empty() {
                return Ok(results);
            }
        }
        Err(Error::Unavailable)
    }

    pub(crate) async fn by_name<T>(
        &self,
        channel: &Channel,
        path: &'static str,
        resource: String,
    ) -> Result<Option<T>, Error>
    where
        T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
    {
        match self
            .rpc(
                channel,
                path,
                Name {
                    parent_id: self.settings.project_id.clone(),
                    name: resource,
                },
                None,
            )
            .await
        {
            Ok(value) => Ok(Some(value)),
            Err(Error::Missing) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn finish(
        &self,
        channel: &Channel,
        stage: &'static str,
        mut operation: Operation,
    ) -> Result<String, Error> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if operation.finished_at.is_some() || operation.status.is_some() {
                if let Some(diagnostic) = Diagnostic::operation(stage, &operation) {
                    return Err(diagnostic.into());
                }
                return Ok(operation.resource_id);
            }
            if operation.id.is_empty() {
                return Err(
                    Diagnostic::rpc(stage, tonic::Status::internal("operation has no ID")).into(),
                );
            }
            let id = operation.id;
            let next = tokio::time::timeout_at(deadline, async {
                tokio::time::sleep(Duration::from_millis(750)).await;
                self.rpc(
                    channel,
                    "/nebius.common.v1.OperationService/Get",
                    Id { id: id.clone() },
                    None,
                )
                .await
            })
            .await;
            operation = next.map_err(|_| Error::OperationPending {
                stage,
                id: safe_reference(&id).unwrap_or_else(|| "unavailable".into()),
            })??;
        }
    }
}
// Resource-scoped keys survive retries and restarts. Nebius parses this header as a UUID.
pub(crate) fn creation_key(operation: &str, resource: &str) -> Uuid {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(format!("inferic-nebius:{operation}:{resource}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

pub(crate) fn channel(uri: &'static str) -> Result<Channel, Error> {
    Ok(Endpoint::from_static(uri)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(14))
        .tls_config(ClientTlsConfig::new().with_webpki_roots())
        .map_err(|_| Error::Unavailable)?
        .connect_lazy())
}

#[cfg(test)]
mod idempotency_tests {
    use super::*;

    #[test]
    fn creation_keys_are_stable_uuids_scoped_to_the_operation_and_resource() {
        let bucket = "project-fixture/inferic-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let key = creation_key("bucket", bucket);
        let encoded = key.to_string();
        assert_eq!(encoded.len(), 36);
        assert_eq!(Uuid::parse_str(&encoded), Ok(key));
        assert_eq!(creation_key("bucket", bucket), key);
        assert_ne!(creation_key("bucket", "project-other/inferic-fixture"), key);
        let id = "1f24f297-948c-4553-80cd-66ea93c4b3c4";
        let operations = ["staging-vm", "spot-vm", "spot-policy"];
        assert_eq!(
            operations
                .iter()
                .map(|operation| creation_key(operation, id))
                .collect::<std::collections::HashSet<_>>()
                .len(),
            operations.len()
        );
    }
}
