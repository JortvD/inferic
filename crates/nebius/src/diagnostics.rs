//! Project provider errors into bounded diagnostics without retaining message bodies.
use std::fmt;

use prost::Message;
use tonic::Code;

use super::wire::{Operation, RpcStatus, ServiceError, ServiceErrorDetail};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    stage: &'static str,
    code: Code,
    detail: Option<&'static str>,
    retry: i32,
    reference: Option<(&'static str, String)>,
    completed: bool,
    policy: Option<&'static str>,
    field: Option<&'static str>,
    quota: Option<(u64, u64)>,
    trace: Option<String>,
    provider_code: Option<String>,
}

pub(super) const CREATE_VM: &str = "VM creation";
pub(super) const CREATE_POLICY: &str = "spot pricing policy creation";
pub(super) const CREATE_BUCKET: &str = "Object Storage bucket creation";

impl Diagnostic {
    pub(super) fn lookup_can_fallback(&self) -> bool {
        matches!(
            self.code,
            Code::Cancelled
                | Code::DeadlineExceeded
                | Code::Unknown
                | Code::Unavailable
                | Code::Internal
        )
    }

    pub(super) fn rpc(stage: &'static str, status: tonic::Status) -> Self {
        let details = RpcStatus::decode(status.details()).ok();
        let mut diagnostic = Self::from_status(
            stage,
            status.code(),
            details.as_ref(),
            status
                .metadata()
                .get("x-request-id")
                .and_then(|id| id.to_str().ok())
                .and_then(safe_reference)
                .map(|id| ("request", id)),
        );
        diagnostic.trace = diagnostic.trace.or_else(|| {
            status
                .metadata()
                .get("x-trace-id")
                .and_then(|id| id.to_str().ok())
                .and_then(safe_reference)
        });
        if status.code() == Code::InvalidArgument
            && status.message().starts_with("invalid idempotency key:")
        {
            diagnostic.detail = Some("Nebius requires a UUID idempotency key");
            diagnostic.field = Some("idempotency key");
        }
        diagnostic
    }

    pub(super) fn operation(stage: &'static str, operation: &Operation) -> Option<Self> {
        let status = operation
            .status
            .as_ref()
            .filter(|status| status.code != 0)?;
        let mut diagnostic = Self::from_status(
            stage,
            Code::from_i32(status.code),
            Some(status),
            safe_reference(&operation.id).map(|id| ("operation", id)),
        );
        diagnostic.completed = true;
        Some(diagnostic)
    }

    fn from_status(
        stage: &'static str,
        code: Code,
        status: Option<&RpcStatus>,
        mut reference: Option<(&'static str, String)>,
    ) -> Self {
        let mut detail = None;
        let mut retry = 0;
        let mut field = None;
        let mut quota = None;
        let mut trace = None;
        let mut provider_code = None;
        for value in status.into_iter().flat_map(|status| &status.details) {
            if value.type_url != "type.googleapis.com/nebius.common.v1.ServiceError" {
                continue;
            }
            let Ok(error) = ServiceError::decode(value.value.as_slice()) else {
                continue;
            };
            if provider_code.is_none()
                && error
                    .code
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphabetic)
            {
                provider_code = safe_reference(&error.code);
            }
            match &error.detail {
                Some(ServiceErrorDetail::BadRequest(error)) if field.is_none() => {
                    field = error
                        .violations
                        .iter()
                        .find_map(|violation| request_field(&violation.field));
                }
                Some(ServiceErrorDetail::QuotaFailure(error)) if quota.is_none() => {
                    quota = error.violations.iter().find_map(|violation| {
                        Some((
                            violation.requested.parse().ok()?,
                            violation.limit.parse().ok()?,
                        ))
                    });
                }
                Some(ServiceErrorDetail::InternalError(error)) => {
                    if reference.is_none() {
                        reference = safe_reference(&error.request_id).map(|id| ("request", id));
                    }
                    if trace.is_none() {
                        trace = safe_reference(&error.trace_id);
                    }
                }
                _ => {}
            }
            if detail.is_none() {
                detail = match error.detail {
                    Some(ServiceErrorDetail::QuotaFailure(_)) => Some("project quota exceeded"),
                    Some(ServiceErrorDetail::NotEnoughResources(_)) => {
                        Some("Nebius has insufficient capacity for the requested resources")
                    }
                    Some(ServiceErrorDetail::TooManyRequests(_)) => {
                        Some("Nebius request rate limit reached")
                    }
                    Some(ServiceErrorDetail::BadRequest(_)) => {
                        Some("Nebius rejected the request parameters")
                    }
                    Some(ServiceErrorDetail::OutOfRange(_)) => {
                        Some("a request value is outside the permitted range")
                    }
                    Some(ServiceErrorDetail::PermissionDenied(_)) => Some("permission denied"),
                    Some(ServiceErrorDetail::ResourceNotFound(_)) => {
                        Some("a referenced resource was not found")
                    }
                    Some(ServiceErrorDetail::BadResourceState(_)) => {
                        Some("a referenced resource is in an incompatible state")
                    }
                    Some(ServiceErrorDetail::OperationConflict(_)) => {
                        Some("another provider operation is in progress")
                    }
                    Some(ServiceErrorDetail::InternalError(_)) => {
                        Some("Nebius reported an internal error")
                    }
                    None => None,
                };
            }
            if retry == 0 {
                retry = error.retry_type;
            }
        }
        Self {
            stage,
            code,
            detail,
            retry,
            reference,
            completed: false,
            policy: None,
            field,
            quota,
            trace,
            provider_code,
        }
    }

    pub(super) fn with_policy(mut self, policy: Option<&'static str>) -> Self {
        self.policy = policy;
        self
    }

    pub fn rejects_launch(&self) -> bool {
        // A completed failed operation is final for this attempt. Preserve
        // idempotent retries for temporary errors from an API call.
        self.completed
            || self.retry == 3
            || (self.retry == 0
                && matches!(
                    self.code,
                    Code::InvalidArgument
                        | Code::NotFound
                        | Code::OutOfRange
                        | Code::ResourceExhausted
                        | Code::AlreadyExists
                        | Code::Unimplemented
                ))
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = self.detail.unwrap_or(match self.code {
            Code::ResourceExhausted => {
                "resource limit reached (Nebius did not specify quota, capacity, or rate limit)"
            }
            Code::FailedPrecondition => "a provider prerequisite was not met",
            Code::InvalidArgument => "Nebius rejected the request parameters",
            Code::PermissionDenied | Code::Unauthenticated => "access denied",
            Code::NotFound => "a referenced resource was not found",
            Code::AlreadyExists => "a resource with this name already exists",
            Code::Aborted => "Nebius aborted the operation",
            Code::Unimplemented => "this Nebius operation is unavailable",
            Code::Internal => "Nebius reported an internal error",
            Code::Unavailable | Code::DeadlineExceeded => "no successful response from Nebius",
            _ => "Nebius returned an error",
        });
        write!(
            out,
            "Nebius {}: {} (gRPC {:?})",
            self.stage, detail, self.code
        )?;
        if let Some((kind, id)) = &self.reference {
            write!(out, " · {kind} {id}")?;
        }
        if let Some(id) = &self.trace {
            write!(out, " · trace {id}")?;
        }
        if let Some(code) = &self.provider_code {
            write!(out, " · provider code {code}")?;
        }
        if let Some(field) = self.field {
            write!(out, " · field {field}")?;
        }
        if let Some((requested, limit)) = self.quota {
            write!(out, " · requested {requested}, quota limit {limit}")?;
        }
        if let Some(policy) = self.policy {
            write!(out, " · {policy}")?;
        }
        if matches!(self.code, Code::PermissionDenied | Code::Unauthenticated)
            && self.stage.starts_with("Object Storage")
        {
            write!(
                out,
                " · check the service account’s bucket permissions in the selected storage project"
            )?;
        }
        match self.retry {
            1 => write!(out, " · Nebius advises retrying the call"),
            2 => write!(out, " · Nebius advises restarting the operation"),
            3 => write!(out, " · Nebius marks this error as final"),
            _ => Ok(()),
        }
    }
}

fn request_field(field: &str) -> Option<&'static str> {
    field.rsplit(['.', '[']).find_map(|part| match part {
        "source_image_id" => Some("boot image"),
        "subnet_id" => Some("subnet"),
        "boot_disk" | "managed_disk" => Some("boot disk"),
        "network_interfaces" => Some("network interface"),
        "resources" | "platform" | "preset" => Some("GPU platform or preset"),
        "spot_pricing_policy" | "max_price" | "max_price_v1" => Some("spot pricing policy"),
        "cloud_init_user_data" => Some("cloud-init"),
        "default_storage_class" | "force_storage_class" => Some("bucket storage class"),
        "versioning_policy" => Some("bucket versioning"),
        "labels" => Some("resource labels"),
        "parent_id" => Some("parent project"),
        "name" => Some("resource name"),
        _ => None,
    })
}

pub(super) fn safe_reference(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 80
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{
        Any, BadRequestField, BadRequestFields, Empty, QuotaFailure, QuotaViolation,
    };

    fn fixture_status(code: Code, detail: ServiceErrorDetail, retry_type: i32) -> RpcStatus {
        RpcStatus {
            code: code as i32,
            details: vec![Any {
                type_url: "type.googleapis.com/nebius.common.v1.ServiceError".into(),
                value: ServiceError {
                    code: "FixtureProviderError".into(),
                    retry_type,
                    detail: Some(detail),
                }
                .encode_to_vec(),
            }],
        }
    }

    #[test]
    fn identifies_bad_idempotency_keys_without_echoing_provider_messages() {
        let status =
            tonic::Status::invalid_argument("invalid idempotency key: sensitive request material");
        let error = Diagnostic::rpc(CREATE_BUCKET, status).to_string();
        assert!(error.contains("Object Storage bucket creation"));
        assert!(error.contains("requires a UUID idempotency key"));
        assert!(!error.contains("sensitive request material"));
    }

    #[test]
    fn classifies_async_quota_failure_and_preserves_safe_operation_reference() {
        let error = Diagnostic::operation(
            CREATE_VM,
            &Operation {
                id: "operation-fixture".into(),
                status: Some(fixture_status(
                    Code::ResourceExhausted,
                    ServiceErrorDetail::QuotaFailure(QuotaFailure {
                        violations: vec![QuotaViolation {
                            limit: "1".into(),
                            requested: "2".into(),
                        }],
                    }),
                    3,
                )),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(error.rejects_launch());
        let line = error.to_string();
        assert!(line.contains("quota exceeded"));
        assert!(line.contains("requested 2, quota limit 1"));
        assert!(line.contains("operation operation-fixture"));
    }

    #[test]
    fn decodes_rpc_details_and_never_uses_unstructured_error_text() {
        let wire = fixture_status(
            Code::InvalidArgument,
            ServiceErrorDetail::BadRequest(BadRequestFields {
                violations: vec![BadRequestField {
                    field: "spec.boot_disk.managed_disk.source_image_id".into(),
                }],
            }),
            0,
        );
        let status = tonic::Status::with_details(
            Code::InvalidArgument,
            "private bootstrap content",
            wire.encode_to_vec().into(),
        );
        let error = Diagnostic::rpc(CREATE_VM, status);
        assert!(error.rejects_launch());
        assert!(error.to_string().contains("field boot image"));
        assert!(!error.to_string().contains("private bootstrap content"));
    }

    #[test]
    fn keeps_rate_limit_retries_distinct_from_capacity_rejections() {
        let wire = fixture_status(
            Code::ResourceExhausted,
            ServiceErrorDetail::TooManyRequests(Empty {}),
            1,
        );
        let status = tonic::Status::with_details(
            Code::ResourceExhausted,
            "ignored",
            wire.encode_to_vec().into(),
        );
        let error = Diagnostic::rpc(CREATE_VM, status);
        assert!(!error.rejects_launch());
        assert!(error.to_string().contains("request rate limit"));
        let wire = fixture_status(
            Code::ResourceExhausted,
            ServiceErrorDetail::NotEnoughResources(Empty {}),
            0,
        );
        let status = tonic::Status::with_details(
            Code::ResourceExhausted,
            "ignored",
            wire.encode_to_vec().into(),
        );
        let error = Diagnostic::rpc(CREATE_VM, status);
        assert!(error.rejects_launch());
        assert!(error.to_string().contains("insufficient capacity"));
    }
}
