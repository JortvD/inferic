use crate::nebius;

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error(
        "Nebius denied access to a project resource. Check that the service account has access to the selected project."
    )]
    Access,
    #[error(
        "Nebius rejected the service-account login. Check that the authorized key ID belongs to this service account and matches the current Inferic setup."
    )]
    CredentialsRejected,
    #[error("The requested cloud resource was not found.")]
    Missing,
    #[error("Nebius is temporarily unavailable. Try again.")]
    Unavailable,
    #[error("Nebius rejected the request.")]
    Rejected,
    #[error(
        "Nebius {stage} did not finish before the polling deadline. Operation {id}. Retry to reconcile the existing operation."
    )]
    OperationPending { stage: &'static str, id: String },
    #[error(
        "Object Storage bucket {bucket} in project {project} belongs to a different installation."
    )]
    BucketOwnership { bucket: String, project: String },
    #[error(
        "Object Storage bucket {bucket} in project {project} uses {actual}. Select Enhanced Throughput for the existing bucket, then retry."
    )]
    BucketStorageClass {
        bucket: String,
        project: String,
        actual: &'static str,
    },
    #[error("No compatible staging VM in project {project} ({region}). {reason}")]
    StagingVmUnavailable {
        project: String,
        region: String,
        reason: &'static str,
    },
    #[error("The selected spot price is ${:.6} per GPU-hour, above the ${:.2} cap.", *.hourly_microusd as f64 / 1_000_000.0, *.cap_cents as f64 / 100.0)]
    Price {
        hourly_microusd: u64,
        cap_cents: u32,
    },
    #[error(
        "The selected GPU offer is no longer listed as compatible preemptible capacity in this project."
    )]
    OfferUnavailable,
    #[error("This provider configuration is invalid.")]
    Invalid,
    #[error("{0}")]
    Nebius(Box<nebius::Diagnostic>),
}

impl From<nebius::Diagnostic> for Error {
    fn from(diagnostic: nebius::Diagnostic) -> Self {
        Self::Nebius(Box::new(diagnostic))
    }
}
