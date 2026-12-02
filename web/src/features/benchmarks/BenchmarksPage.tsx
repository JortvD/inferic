import { useState } from "react";

import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { usePolling } from "@/hooks/usePolling";
import { useLocation } from "@/lib/navigation";

import { BenchmarkRuns } from "./BenchmarkRuns";
import { StartBenchmarkCard } from "./StartBenchmarkCard";
import type { Listing } from "./types";

export default function BenchmarksPage() {
  const { searchParams } = useLocation();
  const [pages, setPages] = useState<number[]>(() => {
    const before = Number(searchParams.get("before"));
    return Number.isSafeInteger(before) && before > 0 ? [before] : [];
  });
  const [error, setError] = useState("");
  const before = pages.at(-1);
  const listing = usePolling<Listing>(`/api/benchmarks${before == null ? "" : "?before=" + before}`, {
    description: "Could not load data",
    interval: 3_000,
  });
  const data = listing.data ?? listing.latest;
  const next = listing.data?.next_before ?? null;
  return (
    <>
      <StartBenchmarkCard data={data} />
      {(error || listing.error) && <Notice tone="error">{error || listing.error}</Notice>}
      <Card title="Benchmark runs" titleId="benchmark-runs">
        {data?.runs.length ? (
          <BenchmarkRuns runs={data.runs} onError={setError} />
        ) : (
          <p className={muted}>{data ? "No benchmark runs yet." : "Loading benchmarks…"}</p>
        )}
        {(pages.length > 0 || data?.next_before != null) && (
          <div className="mt-4">
            <Actions>
              <Button disabled={pages.length === 0} onClick={() => setPages((old) => old.slice(0, -1))}>
                Newer
              </Button>
              <Button
                disabled={next === null}
                onClick={() => {
                  if (next !== null) setPages((old) => [...old, next]);
                }}
              >
                Older
              </Button>
            </Actions>
          </div>
        )}
      </Card>
    </>
  );
}
