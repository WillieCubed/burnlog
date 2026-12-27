import { useEffect, useRef, useState } from "preact/hooks";
import { IconInfo } from "./icons";

const AGENT_LABELS: Record<string, string> = {
  claude: "Claude",
  codex: "Codex",
  antigravity: "Antigravity",
  copilot: "Copilot",
  gemini: "Gemini",
  opencode: "OpenCode",
  lmstudio: "LM Studio",
};

const CATEGORY_LABELS: Record<string, string> = {
  file_read_search: "File reads & search",
  file_edit_write: "File edits",
  other_shell: "Shell commands",
  git_and_pr: "Git & PRs",
  build_and_test: "Builds & tests",
  ci_log_reading: "CI logs",
  ci_polling: "CI polling",
  sleep_wait: "Sleep waits",
  mcp_tools: "MCP tools",
  subagent_and_skill: "Subagents & skills",
  web_fetch: "Web fetch",
  web_research: "Web research",
  other_tool: "Other tools",
};

export function formatAgent(source: string): string {
  const key = source.trim().toLowerCase();
  return AGENT_LABELS[key] ?? (source ? source[0].toUpperCase() + source.slice(1) : source);
}

export function formatCategory(category: string): string {
  const key = category.trim().toLowerCase();
  if (CATEGORY_LABELS[key]) return CATEGORY_LABELS[key];
  if (key.startsWith("mcp:")) {
    const server = category.slice(4).trim();
    return server ? `MCP: ${server}` : "MCP tools";
  }
  const spaced = category.replace(/_/g, " ").trim();
  return spaced ? spaced[0].toUpperCase() + spaced.slice(1) : category;
}

export function formatSlugName(slug: string): string {
  const lower = slug.trim().toLowerCase();
  if (lower === "unmapped") return "Unmapped";
  if (lower === "unattributed") return "Unattributed";
  return slug;
}

export function formatSeverity(severity: string): string {
  const lower = severity.trim().toLowerCase();
  if (lower === "critical") return "Critical";
  if (lower === "warning") return "Warning";
  if (lower === "info") return "Info";
  return severity;
}

export function splitScopedLabel(
  raw: string,
  orgLabels?: Map<string, string>,
): { primary: string; secondary: string | null } {
  const cleaned = raw.trim();
  if (!cleaned) return { primary: cleaned, secondary: null };
  const parts = cleaned.split("/").filter(Boolean);
  if (parts.length === 0) return { primary: cleaned, secondary: null };
  if (parts.every((p) => p.toLowerCase() === "unmapped")) {
    return { primary: "Unmapped", secondary: null };
  }
  if (parts.length === 1) {
    const mapped = orgLabels?.get(parts[0]);
    return { primary: mapped ?? formatSlugName(parts[0]), secondary: null };
  }
  const last = formatSlugName(parts[parts.length - 1]);
  const orgKey = parts[0];
  const orgDisplay = orgLabels?.get(orgKey) ?? formatSlugName(orgKey);
  if (parts.length === 2) {
    return { primary: last, secondary: orgDisplay };
  }
  const middle = parts.slice(1, -1).map(formatSlugName).join(" › ");
  return {
    primary: last,
    secondary: middle && middle.toLowerCase() !== last.toLowerCase() ? `${orgDisplay} › ${middle}` : orgDisplay,
  };
}

export function shortSessionId(sessionKey: string): string {
  const idx = sessionKey.lastIndexOf(":");
  const tail = idx >= 0 ? sessionKey.slice(idx + 1) : sessionKey;
  return tail.length > 8 ? tail.slice(0, 8) : tail;
}

const TOOLTIP_MAX_WIDTH = 272;
const VIEWPORT_MARGIN = 12;

export function RichTooltip({
  title,
  body,
  label,
}: {
  title: string;
  body: string;
  label?: string;
}) {
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const closeTimerRef = useRef<number | null>(null);
  const pointerTypeRef = useRef("");
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ top: number; left: number; side: "top" | "bottom" }>({
    top: 0,
    left: 0,
    side: "bottom",
  });

  const clearCloseTimer = () => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  };

  const computePos = () => {
    const el = triggerRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const side: "top" | "bottom" = rect.bottom + 144 > window.innerHeight ? "top" : "bottom";
    const top = side === "bottom" ? rect.bottom + 8 : rect.top - 8;
    const center = rect.left + rect.width / 2;
    const left = Math.max(
      VIEWPORT_MARGIN,
      Math.min(window.innerWidth - TOOLTIP_MAX_WIDTH - VIEWPORT_MARGIN, center - TOOLTIP_MAX_WIDTH / 2),
    );
    setPos({ top, left, side });
  };

  const show = () => {
    clearCloseTimer();
    computePos();
    setOpen(true);
  };

  const scheduleHide = () => {
    clearCloseTimer();
    closeTimerRef.current = window.setTimeout(() => setOpen(false), 120);
  };

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    const onOutside = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (triggerRef.current && target && triggerRef.current.contains(target)) return;
      if (target instanceof Element && target.closest(".rich-tooltip")) return;
      setOpen(false);
    };
    const onScroll = () => setOpen(false);
    window.addEventListener("keydown", onKey);
    window.addEventListener("mousedown", onOutside);
    window.addEventListener("scroll", onScroll, true);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("mousedown", onOutside);
      window.removeEventListener("scroll", onScroll, true);
    };
  }, [open]);

  useEffect(() => () => clearCloseTimer(), []);

  return (
    <span class="tip-anchor">
      <button
        ref={triggerRef}
        type="button"
        class="tip-trigger"
        aria-label={label ?? `About ${title}`}
        aria-expanded={open}
        // A tap also counts as hover and focus, which would open the tooltip just before the click
        // closed it. Only a mouse opens it by hovering, and only the keyboard by focusing.
        onPointerEnter={(e) => {
          if (e.pointerType === "mouse") show();
        }}
        onPointerLeave={(e) => {
          if (e.pointerType === "mouse") scheduleHide();
        }}
        onPointerDown={(e) => {
          pointerTypeRef.current = e.pointerType;
        }}
        onFocus={(e) => {
          if (e.currentTarget.matches(":focus-visible")) show();
        }}
        onBlur={scheduleHide}
        onClick={(e) => {
          e.stopPropagation();
          const byMouse = pointerTypeRef.current === "mouse";
          pointerTypeRef.current = "";
          if (open && !byMouse) setOpen(false);
          else show();
        }}
      >
        <IconInfo size={13} />
      </button>
      {open && (
        <div
          role="tooltip"
          class={pos.side === "top" ? "rich-tooltip side-top" : "rich-tooltip side-bottom"}
          style={`top:${pos.top}px; left:${pos.left}px;`}
          onMouseEnter={clearCloseTimer}
          onMouseLeave={scheduleHide}
          onClick={(e) => e.stopPropagation()}
        >
          <div class="rich-tooltip-title">{title}</div>
          <div class="rich-tooltip-body">{body}</div>
        </div>
      )}
    </span>
  );
}
