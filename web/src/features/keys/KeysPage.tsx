import { useEffect, useRef, useState } from "react";

import { Button } from "@/components/Button";
import { Page } from "@/components/Page";
import { PageHeading } from "@/components/PageHeading";
import { CostPeriod } from "@/features/costs/CostPeriod";
import { taxLabel } from "@/features/costs/types";
import { useCosts } from "@/features/costs/useCosts";
import { usePolling } from "@/hooks/usePolling";
import { useLocation } from "@/lib/navigation";
import { readPage } from "@/lib/pagination";

import { readStatus } from "./filters";
import { KeyForm } from "./KeyForm";
import { KeyList } from "./KeyList";
import { KeySecret } from "./KeySecret";
import type { ApiKey, Secret } from "./types";

export default function KeysPage({ admin }: { admin: boolean }) {
  const { searchParams } = useLocation();
  const { page: requestedPage, pageSize } = readPage(searchParams);
  const owner = admin ? (searchParams.get("owner") ?? "") : "";
  const status = readStatus(searchParams.get("status"));
  const [days, setDays] = useState(7);
  const { report, error: costError } = useCosts(days);
  const {
    data: keys,
    error: readError,
    refresh,
  } = usePolling<ApiKey[]>("/api/keys", {
    description: "Could not load API keys",
    interval: 5_000,
  });
  const [creating, setCreating] = useState(false);
  const [secret, setSecret] = useState<Secret>();
  const [revoked, setRevoked] = useState<ReadonlySet<string>>(() => new Set());
  const editor = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (creating) editor.current?.scrollIntoView({ block: "nearest" });
  }, [creating]);

  const updatedKeys = revoked.size
    ? keys?.map((key) => (revoked.has(key.id) ? { ...key, status: "revoked" as const } : key))
    : keys;

  return (
    <Page wide>
      <PageHeading
        title="Keys"
        action={
          <Button variant="primary" disabled={creating || !!secret} onClick={() => setCreating(true)}>
            Generate API key
          </Button>
        }
      />
      {creating && (
        <div ref={editor}>
          <KeyForm
            close={() => setCreating(false)}
            onSaved={(value) => {
              setCreating(false);
              setSecret(value);
              void refresh();
            }}
          />
        </div>
      )}
      {secret && <KeySecret secret={secret} onDone={() => setSecret(undefined)} />}
      <KeyList
        admin={admin}
        keys={updatedKeys}
        readError={readError}
        costs={report?.keys}
        costError={costError}
        period={
          <div className="flex flex-wrap items-center gap-2">
            {report && (
              <span className="text-xs text-slate-600">Estimates {taxLabel(report.tax_percent)}</span>
            )}
            <CostPeriod days={days} choose={setDays} />
          </div>
        }
        owner={owner}
        status={status}
        requestedPage={requestedPage}
        pageSize={pageSize}
        onRevoked={(ids) => {
          setRevoked((previous) => new Set([...previous, ...ids]));
          void refresh();
        }}
      />
    </Page>
  );
}
