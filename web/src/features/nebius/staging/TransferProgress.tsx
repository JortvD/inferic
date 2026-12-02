import { ProgressBar } from "@/components/ProgressBar";

import type { Transfer } from "./types";

const size = (bytes: number) =>
  bytes >= 2 ** 30 ? `${(bytes / 2 ** 30).toFixed(2)} GiB` : `${(bytes / 2 ** 20).toFixed(1)} MiB`;

export function TransferProgress({
  transfer,
  upload,
  elapsed,
}: {
  transfer: Transfer;
  upload: boolean;
  elapsed: number | null;
}) {
  const fraction = Math.min(1, transfer.bytes / transfer.total_bytes);
  const reused = transfer.reused_bytes ?? 0;
  const verified = transfer.verified_bytes ?? 0;
  const moved = transfer.bytes - reused;
  const rate = elapsed && elapsed > 0 ? moved / elapsed : 0;
  return (
    <div className="space-y-2.5">
      <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs tabular-nums">
        <span className="font-medium text-slate-800">
          {size(transfer.bytes)} of {size(transfer.total_bytes)} {upload ? "processed" : "downloaded"}
        </span>
        <span className="font-semibold text-blue-800">{Math.floor(fraction * 100)}%</span>
      </div>
      <ProgressBar label={upload ? "Model bytes processed" : "Model bytes downloaded"} fraction={fraction} />
      <dl className="flex flex-wrap gap-x-5 gap-y-1 text-xs text-slate-700 tabular-nums">
        <div>
          <dt className="inline">Files verified </dt>
          <dd className="inline font-medium">
            {transfer.files} / {transfer.total_files}
          </dd>
        </div>
        {!upload && verified > 0 && (
          <div>
            <dt className="inline">Verified </dt>
            <dd className="inline font-medium">{size(verified)}</dd>
          </div>
        )}
        {upload && (
          <div>
            <dt className="inline">Uploaded </dt>
            <dd className="inline font-medium">{size(moved)}</dd>
          </div>
        )}
        {upload && Boolean(transfer.reused_files) && (
          <div>
            <dt className="inline">Reused </dt>
            <dd className="inline font-medium">
              {size(reused)} · {transfer.reused_files} files
            </dd>
          </div>
        )}
        {rate > 0 && (
          <div>
            <dt className="inline">Average rate </dt>
            <dd className="inline font-medium">{(rate / 2 ** 20).toFixed(1)} MiB/s</dd>
          </div>
        )}
      </dl>
    </div>
  );
}
