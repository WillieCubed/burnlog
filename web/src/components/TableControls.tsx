import { fmtNum } from "../api";
import { IconArrowDown, IconArrowUp, IconSearch, IconX } from "../icons";
import { RichTooltip } from "../ui";

export type SortDir = "asc" | "desc";

export function toggleSort<K extends string>(
  curKey: K,
  curDir: SortDir,
  nextKey: K,
  defaultDir: SortDir = "desc",
): [K, SortDir] {
  if (curKey === nextKey) return [curKey, curDir === "desc" ? "asc" : "desc"];
  return [nextKey, defaultDir];
}

export function SortHeader<K extends string>({
  label,
  col,
  sortKey,
  sortDir,
  align,
  className,
  tooltip,
  onSort,
}: {
  label: string;
  col: K;
  sortKey: K;
  sortDir: SortDir;
  align?: "num";
  className?: string;
  tooltip?: { title: string; body: string };
  onSort: (col: K) => void;
}) {
  const active = sortKey === col;
  const thClass = [align, className].filter(Boolean).join(" ") || undefined;
  return (
    <th
      class={thClass}
      aria-sort={active ? (sortDir === "asc" ? "ascending" : "descending") : "none"}
    >
      <span class="th-inner">
        <button
          type="button"
          class={active ? "sort-btn active" : "sort-btn"}
          onClick={() => onSort(col)}
        >
          <span>{label}</span>
          <span class={active ? "sort-icon-slot active" : "sort-icon-slot"} aria-hidden="true">
            {active ? (
              sortDir === "asc" ? (
                <IconArrowUp size={12} />
              ) : (
                <IconArrowDown size={12} />
              )
            ) : null}
          </span>
        </button>
        {tooltip && <RichTooltip title={tooltip.title} body={tooltip.body} />}
      </span>
    </th>
  );
}

export function TableSearch({
  value,
  onChange,
  placeholder,
  ariaLabel,
  shown,
  total,
}: {
  value: string;
  onChange: (next: string) => void;
  placeholder: string;
  ariaLabel: string;
  shown?: number;
  total?: number;
}) {
  const hasQuery = value.trim().length > 0;
  return (
    <>
      {hasQuery && shown !== undefined && total !== undefined && (
        <span class="panel-meta">
          {fmtNum(shown)} of {fmtNum(total)}
        </span>
      )}
      <div class="search-wrap table-search">
        <IconSearch size={14} class="search-icon" />
        <input
          type="search"
          aria-label={ariaLabel}
          placeholder={placeholder}
          value={value}
          onInput={(e) => onChange((e.target as HTMLInputElement).value)}
        />
        {hasQuery && (
          <button
            type="button"
            class="search-clear"
            aria-label={`Clear ${ariaLabel.toLowerCase()}`}
            onClick={() => onChange("")}
          >
            <IconX size={12} />
          </button>
        )}
      </div>
    </>
  );
}
