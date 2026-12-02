import { formatBytes } from "./format";
import type { Transfer } from "./types";

const exportTransferUnits: Record<string, [string, string]> = {
  "gpu_export/discover": ["blocks", "discovered"],
  "gpu_export/discover/groups": ["cache groups", "detected"],
  "gpu_export/upload": ["discovered blocks", "uploaded"],
  "gpu_export/upload/read": ["discovered blocks", "read"],
  "gpu_export/upload/groups": ["cache groups", "uploaded together"],
  "gpu_export/manifest": ["blocks", "included"],
};

export function TransferProgress({
  value,
  title,
  milliseconds,
  active,
  phaseKey,
}: {
  value: Transfer;
  title: string;
  milliseconds: number;
  active: boolean;
  phaseKey: string;
}) {
  const { bytes, total_bytes: totalBytes, files, total_files: totalFiles } = value;
  const countsOnly = totalBytes === 0 && totalFiles > 0;
  const maximum = countsOnly ? totalFiles : totalBytes;
  const current = countsOnly ? files : bytes;
  const percentage = maximum > 0 ? Math.min(100, Math.floor((100 * current) / maximum)) : null;
  const rate =
    milliseconds >= 1000 && bytes > 0 ? formatBytes((bytes * 1000) / milliseconds) + "/s avg" : null;
  const units = exportTransferUnits[phaseKey];
  const count = totalFiles > 0 ? `${files} of ${totalFiles}` : files.toString();
  const checkpointSummary = units && `${count} ${units[0]} ${units[1]}`;
  return (
    <div className="space-y-2 rounded-lg bg-slate-950/[0.035] px-3 py-2.5">
      <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 text-xs tabular-nums">
        <span className="font-semibold text-slate-800">
          {checkpointSummary ??
            (countsOnly
              ? `${files} of ${totalFiles} ${phaseKey.endsWith("/shards") ? "shards read" : "checks passed"}`
              : formatBytes(bytes) + (totalBytes > 0 ? " of " + formatBytes(totalBytes) : " transferred"))}
        </span>
        {percentage !== null && <span className="font-semibold text-slate-800">{percentage}%</span>}
      </div>
      {(percentage !== null || active) && (
        <progress
          className="worker-progress block w-full"
          aria-label={title + " progress"}
          aria-valuetext={percentage === null ? undefined : `${percentage}%`}
          max={maximum || 100}
          value={percentage === null ? undefined : Math.min(current, maximum)}
        />
      )}
      {(units ? bytes > 0 : !countsOnly && (totalFiles > 0 || files > 0 || rate)) && (
        <div className="flex flex-wrap justify-between gap-x-3 gap-y-1 text-xs text-slate-600 tabular-nums">
          {units ? (
            <span>{formatBytes(bytes)}</span>
          ) : totalFiles > 0 ? (
            <span>
              {files} of {totalFiles} items verified
            </span>
          ) : files > 0 ? (
            <span>{files} items transferred</span>
          ) : null}
          {rate && <span>{rate}</span>}
        </div>
      )}
    </div>
  );
}
