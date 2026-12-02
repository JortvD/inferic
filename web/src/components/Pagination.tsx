import { pageSizes } from "@/lib/pagination";

import { Button } from "./Button";
import { Select } from "./Select";
import { muted } from "./styles";

export function Pagination({
  label,
  item,
  page,
  pageSize,
  total,
  onPage,
  onPageSize,
}: {
  label: string;
  item: string;
  page: number;
  pageSize: number;
  total: number | undefined;
  onPage: (page: number) => void;
  onPageSize: (size: number) => void;
}) {
  const offset = (page - 1) * pageSize;
  return (
    <nav
      aria-label={label}
      className="mt-4 flex flex-wrap items-center justify-between gap-3 border-t border-slate-100 pt-4"
    >
      <p className={muted} role="status">
        {total === 0
          ? `0 ${item}`
          : total != null
            ? `${offset + 1}–${Math.min(offset + pageSize, total)} of ${total} ${item}`
            : ""}
      </p>
      <div className="ml-auto flex flex-wrap items-center justify-end gap-2">
        <label className="flex items-center gap-2 text-xs text-slate-600">
          Rows per page
          <Select
            compact
            value={pageSize}
            onChange={(event) => onPageSize(Number(event.currentTarget.value))}
          >
            {pageSizes.map((size) => (
              <option key={size} value={size}>
                {size}
              </option>
            ))}
          </Select>
        </label>
        <Button compact disabled={total == null || page <= 1} onClick={() => onPage(page - 1)}>
          Newer
        </Button>
        <Button compact disabled={total == null || page * pageSize >= total} onClick={() => onPage(page + 1)}>
          Older
        </Button>
      </div>
    </nav>
  );
}
