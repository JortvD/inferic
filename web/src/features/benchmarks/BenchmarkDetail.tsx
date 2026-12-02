import { Fragment, useState } from "react";

import { Notice } from "@/components/Notice";
import { PageHeading } from "@/components/PageHeading";
import { link, muted } from "@/components/styles";
import { usePolling } from "@/hooks/usePolling";

import { BenchmarkLogs } from "./BenchmarkLogs";
import { BenchmarkPhases } from "./BenchmarkPhases";
import { BenchmarkRequestTraces } from "./BenchmarkRequestTraces";
import { BenchmarkResults } from "./BenchmarkResults";
import { BenchmarkTimeline } from "./BenchmarkTimeline";
import { CancelBenchmarkButton } from "./CancelBenchmarkButton";
import { CandidateComparison } from "./CandidateComparison";
import { date, label } from "./format";
import { HardwareCard } from "./HardwareCard";
import type { CandidateSelection, Evidence, Summary } from "./types";
import { useEvidence } from "./useEvidence";

interface Selection {
  candidate: CandidateSelection | null;
  range: number | null;
  revision: number;
}

export default function BenchmarkDetail({ id }: { id: string }) {
  const [workload, setWorkload] = useState("");
  const [concurrency, setConcurrency] = useState("");
  const [selection, setSelection] = useState<Selection>({ candidate: null, range: null, revision: 0 });
  const [error, setError] = useState("");
  const filters = new URLSearchParams();
  if (workload) filters.set("group", workload);
  if (concurrency) filters.set("concurrency", concurrency);
  const filtered = filters.size > 0;
  const summary = usePolling<Summary>(`/api/benchmarks/${id}?${filters}`, {
    description: "Could not load data",
    interval: 3_000,
  });
  const document = summary.data ?? summary.latest;
  const { events, error: feedError } = useEvidence(id, document?.through_cursor ?? 0);

  if (!document || document.run.id !== id) {
    return (
      <>
        <PageHeading level={2} title="Benchmark" />
        {summary.error ? (
          <Notice tone="error">{summary.error}</Notice>
        ) : (
          <p className={muted}>Loading benchmark…</p>
        )}
      </>
    );
  }

  const { run, ranking } = document;
  const { candidates } = ranking.results;
  const { candidate, range, revision } = selection;

  function choose(candidate: CandidateSelection | null, range: number | null = null) {
    setSelection((previous) => ({ candidate, range, revision: previous.revision + 1 }));
  }

  const matches = (event: Evidence) =>
    (!candidate || (candidate.id === event.candidate && candidate.phase === event.phase)) &&
    (range === null || Math.abs(range - event.offset_ms) <= 15_000);
  const requests = events
    .filter(
      (event) =>
        event.kind === "request" &&
        matches(event) &&
        (!filtered ||
          candidates.some((item) =>
            item.scenarios.some((scenario) => scenario.scenario === event.data["scenario"]),
          )),
    )
    .reverse();
  const logs = events
    .filter((event) => ["log", "dropped", "rejection"].includes(event.kind) && matches(event))
    .reverse();
  const samples = events.filter((event) => event.kind === "resource" && matches(event));
  const end = Math.max(60_000, events.at(-1)?.offset_ms ?? 0);

  return (
    <>
      <a href="/settings?tab=benchmarks" className={`text-sm ${link}`}>
        ← Benchmark runs
      </a>
      <PageHeading
        level={2}
        title={`${label(run.mode)} benchmark`}
        description={`Started ${date(run.started_ms)} · Worker-local measurements`}
        action={<CancelBenchmarkButton run={run} onError={setError} />}
      />
      {(error || summary.error || feedError) && (
        <Notice tone="error">{error || summary.error || feedError}</Notice>
      )}
      {run.reason && <Notice tone={run.status === "failed" ? "error" : "warning"}>{run.reason}</Notice>}
      <HardwareCard run={run} />
      <BenchmarkResults summary={document} />
      <BenchmarkPhases events={events} select={choose} />
      <BenchmarkTimeline
        events={events}
        end={end}
        range={range}
        select={(time) => choose(null, time)}
        candidate={candidate?.id}
      />
      <CandidateComparison
        candidates={candidates}
        selected={candidate}
        clearable={candidate !== null || range !== null}
        samples={samples}
        workload={workload}
        concurrency={concurrency}
        setWorkload={setWorkload}
        setConcurrency={setConcurrency}
        choose={choose}
      />
      <Fragment key={revision}>
        <BenchmarkRequestTraces
          requests={requests}
          clearTime={
            range === null ? undefined : () => setSelection((previous) => ({ ...previous, range: null }))
          }
        />
        <BenchmarkLogs logs={logs} />
      </Fragment>
    </>
  );
}
