use super::{
    require_run,
    results::{self, Filter},
};
use crate::{
    app::Shared,
    http::{ApiError, api_error, internal},
};
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use flate2::{Compression, write::GzEncoder};
use inferic_protocol::benchmark::{CORPUS_SEED, CORPUS_VERSION, SCHEMA_VERSION};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, Write};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

fn summary(
    app: &Shared,
    id: Uuid,
    filter: &Filter,
) -> Result<(Value, results::Results, i64), ApiError> {
    let (run, cursor) = app
        .store
        .benchmark_snapshot(id)
        .map_err(internal)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Benchmark run not found"))?;
    let records = app
        .store
        .benchmark_ranking_records(id, cursor)
        .map_err(internal)?;
    let confirmed_finish = run.status == "completed";
    let scores = results::summarize(&records, filter, confirmed_finish);
    let complete = json!({
        "run_finished": !matches!(run.status.as_str(),"running"|"cancelling"),
        "restoration_verified":records.iter().any(|record| record.event["kind"]=="terminal" && record.event["data"]["restored"]==true),
        "unacknowledged_tail_may_be_lost":matches!(run.status.as_str(),"interrupted"|"running"|"cancelling"),
        "dropped_diagnostic_samples":records.iter().filter(|record|record.event["kind"]=="dropped")
            .filter_map(|record|record.event["data"]["count"].as_u64()).sum::<u64>(),
        "diagnostic_gap_markers":records.iter().filter(|record|record.event["kind"]=="dropped").count(),
    });
    let document = json!({
        "schema_version":SCHEMA_VERSION,
        "scope":"worker_local",
        "run": run,
        "through_cursor":cursor,"completeness":complete,
        "corpus":{"version":CORPUS_VERSION,"seed":CORPUS_SEED},
        "units":{"offsets":"milliseconds from worker monotonic run start",
            "utc_ms":"Unix epoch milliseconds projected from worker run start; gateway records carry their own clock",
            "throughput":"tokens/second","vram_mib":"MiB","power_w":"W","clocks":"MHz",
            "cpu_engine":"percent of one CPU","disk_io":"sectors and milliseconds"},
        "ranking":{"balanced_threshold":1.03,"maximum_group_latency_regression":0.10,
            "group_weights":[1,1,1],"latency_ratio":"baseline/candidate",
            "throughput_ratio":"candidate/baseline","minimum_gap_ms_for_ratio":0.001,
            "method":"Matched fixture and concurrency medians, geometric mean ratios per metric and group. Concurrent throughput uses total post-first-event tokens across the scenario decode span.",
            "p95":"nearest-rank over inter-checkpoint delivery gaps within each scenario",
            "results":scores},
    });
    Ok((document, scores, cursor))
}

pub async fn detail(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    Query(filter): Query<Filter>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(summary(&app, id, &filter)?.0))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Json,
    Csv,
    Evidence,
}

#[derive(Deserialize)]
pub struct Export {
    format: Format,
}

pub async fn export(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    Query(query): Query<Export>,
) -> Result<Response, ApiError> {
    require_run(&app, id)?;
    let (summary, results, through) = summary(&app, id, &Filter::default())?;
    let (mime, extension, body) = match query.format {
        Format::Json => ("application/json", "json", Body::from(summary.to_string())),
        Format::Csv => (
            "text/csv; charset=utf-8",
            "csv",
            Body::from(results::csv(&results)),
        ),
        Format::Evidence => {
            let (outgoing, receiver) = mpsc::channel(8);
            tokio::task::spawn_blocking(move || {
                let result = evidence(&app, id, through, summary, outgoing);
                if let Err(error) = result {
                    tracing::warn!(%error,%id,"benchmark evidence export stopped");
                }
            });
            (
                "application/gzip",
                "jsonl.gz",
                Body::from_stream(ReceiverStream::new(receiver)),
            )
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"inferic-benchmark-{id}.{extension}\""),
            ),
        ],
        body,
    )
        .into_response())
}

fn evidence(
    app: &Shared,
    id: Uuid,
    through: i64,
    summary: Value,
    outgoing: mpsc::Sender<Result<Bytes, io::Error>>,
) -> anyhow::Result<()> {
    let mut writer = GzEncoder::new(
        io::BufWriter::with_capacity(32 * 1024, ChunkWriter(outgoing)),
        Compression::fast(),
    );
    serde_json::to_writer(&mut writer, &json!({"kind":"summary","data":summary}))?;
    writer.write_all(b"\n")?;
    let mut cursor = 0;
    let mut count = 0_i64;
    loop {
        let records = app
            .store
            .benchmark_records_through(id, cursor, through, 200, None)?;
        if records.is_empty() {
            break;
        }
        for record in records {
            cursor = record.cursor;
            count += 1;
            serde_json::to_writer(&mut writer, &record)?;
            writer.write_all(b"\n")?;
        }
    }
    serde_json::to_writer(
        &mut writer,
        &json!({"kind":"export_end","events":count,"through_cursor":through}),
    )?;
    writer.write_all(b"\n")?;
    writer.finish()?.flush()?;
    Ok(())
}

struct ChunkWriter(mpsc::Sender<Result<Bytes, io::Error>>);

impl Write for ChunkWriter {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(chunk)))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client stopped reading"))?;
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
