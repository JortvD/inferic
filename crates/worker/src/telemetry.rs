use inferic_protocol::{PhaseStatus, Report, Transfer, WorkerPhase};
use std::time::Instant;
use tokio::sync::mpsc;

pub struct Phase<'a> {
    reports: &'a mpsc::Sender<Report>,
    key: String,
    title: &'static str,
    start: Instant,
}

impl<'a> Phase<'a> {
    pub async fn start(
        reports: &'a mpsc::Sender<Report>,
        key: impl Into<String>,
        title: &'static str,
        detail: Option<String>,
        transfer: Option<Transfer>,
    ) -> Self {
        let phase = Self {
            reports,
            key: key.into(),
            title,
            start: Instant::now(),
        };
        phase.send(PhaseStatus::Running, detail, transfer).await;
        phase
    }

    pub fn start_now(
        reports: &'a mpsc::Sender<Report>,
        key: impl Into<String>,
        title: &'static str,
        detail: Option<String>,
        transfer: Option<Transfer>,
    ) -> Self {
        let phase = Self {
            reports,
            key: key.into(),
            title,
            start: Instant::now(),
        };
        phase.progress(detail, transfer);
        phase
    }

    pub fn progress(&self, detail: Option<String>, transfer: Option<Transfer>) {
        let update = self.update(PhaseStatus::Running, detail, transfer);
        tracing::info!(phase = %update.key, elapsed_ms = update.elapsed_ms, ?update.transfer, ?update.detail, "worker phase progress");
        let _ = self.reports.try_send(Report::WorkerPhase { update });
    }

    pub async fn done(self, detail: Option<String>, transfer: Option<Transfer>) {
        self.send(PhaseStatus::Done, detail, transfer).await;
    }

    pub async fn failed(self, error: &anyhow::Error) {
        self.send(PhaseStatus::Failed, Some(format!("{error:#}")), None)
            .await;
    }

    pub async fn skipped(self, reason: String) {
        self.send(PhaseStatus::Skipped, Some(reason), None).await;
    }

    pub fn finish_now(
        self,
        status: PhaseStatus,
        detail: Option<String>,
        transfer: Option<Transfer>,
    ) {
        let update = self.update(status, detail, transfer);
        Self::log(&update);
        let _ = self.reports.try_send(Report::WorkerPhase { update });
    }

    async fn send(&self, status: PhaseStatus, detail: Option<String>, transfer: Option<Transfer>) {
        let update = self.update(status, detail, transfer);
        Self::log(&update);
        let _ = self.reports.send(Report::WorkerPhase { update }).await;
    }

    fn log(update: &WorkerPhase) {
        if update.status == PhaseStatus::Failed {
            tracing::warn!(phase = %update.key, title = %update.title, elapsed_ms = update.elapsed_ms, ?update.detail, "worker phase failed");
        } else {
            tracing::info!(phase = %update.key, title = %update.title, status = ?update.status, elapsed_ms = update.elapsed_ms, ?update.detail, ?update.transfer, "worker phase");
        }
    }

    fn update(
        &self,
        status: PhaseStatus,
        detail: Option<String>,
        transfer: Option<Transfer>,
    ) -> WorkerPhase {
        WorkerPhase {
            key: self.key.clone(),
            title: self.title.into(),
            status,
            elapsed_ms: self.start.elapsed().as_millis() as u64,
            measured_start_ms: None,
            detail,
            transfer,
        }
    }
}

pub fn transfer(
    bytes: u64,
    total_bytes: u64,
    files: usize,
    total_files: usize,
) -> Option<Transfer> {
    Some(Transfer {
        bytes,
        total_bytes,
        files,
        total_files,
    })
}
