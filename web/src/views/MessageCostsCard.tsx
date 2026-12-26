import { useState } from "preact/hooks";
import { MessageCosts, fmtNum, fmtUsd } from "../api";
import { RichTooltip } from "../ui";

type MessageOrder = "spend" | "sent";

const COLLAPSED_COUNT = 8;

export function MessageCostsCard({ costs }: { costs: MessageCosts }) {
  const [order, setOrder] = useState<MessageOrder>("spend");
  const [showAll, setShowAll] = useState(false);
  const [openAt, setOpenAt] = useState<number | null>(null);

  const total = costs.messages.length;
  const ordered = costs.messages.map((message, idx) => ({ message, idx }));
  if (order === "spend") ordered.sort((a, b) => b.message.cost_usd - a.message.cost_usd);
  const visible = showAll ? ordered : ordered.slice(0, COLLAPSED_COUNT);
  const maxCost = Math.max(...costs.messages.map((m) => m.cost_usd), 0);

  return (
    <div class="card">
      <div class="panel-head">
        <div class="panel-head-actions">
          <h2 class="panel-title">
            <span class="th-inner">
              <span>Your messages</span>
              <RichTooltip
                title="Spend per message"
                body="Every turn from your message until your next one. A subagent still running when you send another message counts toward the newer one."
              />
            </span>
          </h2>
          <div class="segmented" role="tablist" aria-label="Message order">
            {(
              [
                ["spend", "By spend"],
                ["sent", "In order"],
              ] as [MessageOrder, string][]
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                role="tab"
                aria-selected={order === id}
                class={order === id ? "active" : ""}
                onClick={() => setOrder(id)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
        <span class="panel-meta">
          {fmtNum(visible.length)} of {fmtNum(total)}
        </span>
      </div>

      <div class="message-list">
        {visible.map(({ message, idx }) => {
          const open = openAt === idx;
          return (
            <button
              key={idx}
              type="button"
              class={open ? "message-row open" : "message-row"}
              aria-expanded={open}
              onClick={() => setOpenAt(open ? null : idx)}
            >
              <span class="message-text">{message.text}</span>
              <span class="message-cost">{fmtUsd(message.cost_usd)}</span>
              <span class="meter" aria-hidden="true">
                <span
                  class="meter-fill chart-6"
                  style={`width:${maxCost > 0 ? (message.cost_usd / maxCost) * 100 : 0}%`}
                />
              </span>
              <span class="message-turns">
                {fmtNum(message.turns)} {message.turns === 1 ? "turn" : "turns"}
              </span>
            </button>
          );
        })}
      </div>

      {(total > COLLAPSED_COUNT || costs.turns_before_first > 0) && (
        <div class="table-footer">
          <span>
            {costs.turns_before_first > 0 &&
              `${fmtUsd(costs.cost_before_first_usd)} was spent before your first message.`}
          </span>
          {total > COLLAPSED_COUNT && (
            <button type="button" class="btn btn-compact" onClick={() => setShowAll(!showAll)}>
              {showAll ? "Show fewer" : `Show all ${fmtNum(total)}`}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
