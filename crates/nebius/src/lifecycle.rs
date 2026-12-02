use crate::{
    diagnostics::safe_reference,
    wire::{Operation, PricingPolicyStatus, VmState, VmStatus},
};
use inferic_provider::{ShutdownEvidence, Status};

pub(crate) fn completed_operation_code(operation: &Operation) -> Option<i32> {
    operation.status.as_ref().map(|status| status.code)
}

pub(crate) fn needs_create_outcome(status: &VmStatus) -> bool {
    !status.reconciling && matches!(status.state(), VmState::Stopped | VmState::Error)
}

pub(crate) fn is_operation(operation: &Operation, action: &str, description: &str) -> bool {
    operation.description == description
        || operation.request.as_ref().is_some_and(|request| {
            request
                .type_url
                .strip_prefix("type.googleapis.com/nebius.compute.v1.")
                .and_then(|name| name.strip_suffix("InstanceRequest"))
                == Some(action)
        })
}

pub(crate) fn pricing_context(status: PricingPolicyStatus) -> Option<&'static str> {
    match (status.state, status.scheduling_state) {
        (2, 2) => Some("Nebius reports the spot price is above the policy cap for scheduling"),
        (1, _) => Some("the spot pricing policy is still being created"),
        (3, _) => Some("the spot pricing policy is being deleted"),
        (4, _) => Some("the spot pricing policy is being updated"),
        _ => None,
    }
}

pub(crate) fn known_maintenance_reason(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "HW_GPU_PCI_FALLEN_OFF_BUS" => "GPU fell off the PCI bus",
        "HW_GPU_PCI_CONFIG_ERROR" => "GPU PCI configuration error",
        "HW_GPU_NVLINK_DOWN" => "GPU NVLink down",
        "HW_GPU_XID_62" => "GPU microcontroller halted (Xid 62)",
        "HW_GPU_XID_109" => "GPU context-switch timeout (Xid 109)",
        "HW_GPU_XID_119" => "GPU system processor timeout (Xid 119)",
        "HW_GPU_FW_VERSION_UNAVAILABLE" => "GPU firmware version unavailable",
        "HW_GPU_DRIVER_INIT_FAILED" => "NVIDIA driver initialization failed",
        "HW_IB_LINK_DOWN" => "InfiniBand link down",
        "HW_IB_PCI_FALLEN_OFF_BUS" => "InfiniBand adapter fell off the PCI bus",
        "HW_IB_PCI_CONFIG_ERROR" => "InfiniBand PCI configuration error",
        "HW_NODE_OFFLINE" => "VM host went offline",
        "OTHER" => "other provider maintenance",
        _ => return None,
    })
}

pub(crate) fn lifecycle_evidence(
    operations: &[Operation],
    notice_at: Option<i64>,
) -> Option<ShutdownEvidence> {
    let lifecycle = operations
        .iter()
        .filter_map(|operation| {
            let finished = operation.finished_at.as_ref()?.seconds;
            if completed_operation_code(operation) != Some(0)
                || notice_at.is_some_and(|notice| finished < notice.saturating_sub(5))
            {
                return None;
            }
            let preempted = if is_operation(operation, "Preempt", "Preempt Instance")
                || matches!(
                    operation.description.as_str(),
                    "Instance preempted" | "Instance was preempted"
                ) {
                Some(true)
            } else if is_operation(operation, "Stop", "Stop Instance") {
                // A manual stop issued after the notice cannot explain the signal.
                if notice_at.is_some_and(|notice| {
                    operation
                        .created_at
                        .as_ref()
                        .is_none_or(|created| created.seconds > notice.saturating_add(5))
                }) {
                    return None;
                }
                Some(false)
            } else if is_operation(operation, "Start", "Start Instance") {
                None
            } else {
                return None;
            };
            Some((finished, preempted, operation))
        })
        .max_by_key(|(finished, _, _)| *finished);
    let (_, preempted, operation) = lifecycle?;
    let preempted = preempted?;
    let mut diagnostic = if preempted {
        "Nebius recorded spot preemption"
    } else {
        "Nebius recorded a Stop Instance operation"
    }
    .to_owned();
    if let Some(id) = safe_reference(&operation.id) {
        diagnostic.push_str(&format!(" · operation {id}"));
    }
    Some(ShutdownEvidence {
        preempted,
        diagnostic,
    })
}

pub(crate) fn stop_diagnostic(
    status: &VmStatus,
    operations: &[Operation],
    operations_observed: bool,
    pricing: Option<&str>,
) -> String {
    let mut line = match lifecycle_evidence(operations, None) {
        Some(evidence) => evidence.diagnostic,
        _ if status.state() == VmState::Error => {
            "Nebius reported VM state ERROR without a confirmed cause".into()
        }
        _ => "Nebius reported a stopped spot VM. Preemption was not confirmed".into(),
    };
    if !operations_observed {
        line.push_str(" · VM operation history unavailable");
    }
    if let Some(id) = safe_reference(&status.maintenance_event_id) {
        line.push_str(&format!(" · associated Nebius maintenance event {id}"));
    }
    if let Some(pricing) = pricing {
        line.push_str(&format!(" · {pricing}"));
    }
    line
}

pub(crate) fn observed_vm_status(status: Option<&VmStatus>, create_code: Option<i32>) -> Status {
    let Some(status) = status else {
        return Status::Booting;
    };
    match (status.state(), status.reconciling, create_code) {
        (VmState::Running, _, _) => Status::Ready,
        (VmState::Deleting, _, _) => Status::Stopped,
        (VmState::Stopped | VmState::Error, false, Some(code)) if code != 0 => {
            Status::ProvisioningFailed
        }
        (VmState::Stopped, false, _) => Status::Stopped,
        (VmState::Error, false, _) => Status::RuntimeError,
        _ => Status::Booting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{RpcStatus, Timestamp};
    #[test]
    fn waits_for_reconciliation_before_treating_a_stopped_vm_as_terminal() {
        for state in [VmState::Stopped, VmState::Error] {
            let mut observed = VmStatus {
                state: state as i32,
                reconciling: true,
                ..Default::default()
            };
            assert_eq!(observed_vm_status(Some(&observed), None), Status::Booting);
            observed.reconciling = false;
            let terminal = if state == VmState::Stopped {
                Status::Stopped
            } else {
                Status::RuntimeError
            };
            assert_eq!(observed_vm_status(Some(&observed), None), terminal);
            assert_eq!(observed_vm_status(Some(&observed), Some(0)), terminal);
            assert_eq!(
                observed_vm_status(Some(&observed), Some(10)),
                Status::ProvisioningFailed
            );
        }
    }

    #[test]
    fn attributes_preemption_only_to_explicit_provider_evidence() {
        let stopped = VmStatus {
            state: VmState::Stopped as i32,
            ..Default::default()
        };
        let pricing = pricing_context(PricingPolicyStatus {
            state: 2,
            scheduling_state: 2,
        });
        let line = stop_diagnostic(&stopped, &[], true, pricing);
        assert!(line.contains("Preemption was not confirmed"));
        assert!(line.contains("above the policy cap"));
        let operation = |description: &str, seconds| Operation {
            id: "operation-fixture".into(),
            description: description.into(),
            finished_at: Some(Timestamp { seconds }),
            status: Some(RpcStatus::default()),
            ..Default::default()
        };
        let stopped = operation("Stop Instance", 1);
        assert!(
            lifecycle_evidence(std::slice::from_ref(&stopped), None)
                .unwrap()
                .diagnostic
                .contains("Stop Instance")
        );
        let preempted = operation("Preempt Instance", 2);
        assert!(
            lifecycle_evidence(&[preempted.clone(), stopped], None)
                .unwrap()
                .diagnostic
                .contains("recorded spot preemption")
        );
        let restarted = operation("Start Instance", 3);
        assert!(lifecycle_evidence(&[preempted, restarted], None).is_none());
    }

    #[test]
    fn shutdown_notice_ignores_stale_preemptions_and_subsequent_stop_requests() {
        let operation = |description: &str, created, finished, code| Operation {
            id: "operation-fixture".into(),
            description: description.into(),
            created_at: Some(Timestamp { seconds: created }),
            finished_at: Some(Timestamp { seconds: finished }),
            status: Some(RpcStatus {
                code,
                ..Default::default()
            }),
            ..Default::default()
        };
        let stale = operation("Instance preempted", 30, 60, 0);
        let failed = operation("Preempt Instance", 100, 104, 13);
        let late_stop = operation("Stop Instance", 130, 170, 0);
        assert!(lifecycle_evidence(&[stale, failed, late_stop.clone()], Some(100)).is_none());

        let stop = operation("Stop Instance", 99, 150, 0);
        let observed = lifecycle_evidence(&[stop, late_stop.clone()], Some(100)).unwrap();
        assert!(!observed.preempted);
        assert!(observed.diagnostic.contains("Stop Instance"));

        let preemption = operation("Instance was preempted", 99, 160, 0);
        let observed = lifecycle_evidence(&[preemption, late_stop], Some(100)).unwrap();
        assert!(observed.preempted);
        assert!(observed.diagnostic.contains("operation-fixture"));
    }
}
