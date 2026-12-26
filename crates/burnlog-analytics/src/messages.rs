//! Splits a session's spend across the messages a person sent in it.

use burnlog_core::{TurnRecord, UserMessage};
use serde::Serialize;

/// Spend that followed one message, up to the person's next message.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageCost {
    pub text: String,
    pub timestamp_ms: i64,
    pub last_turn_ms: i64,
    pub turns: usize,
    pub cost_usd: f64,
}

/// A session's spend split by message, in the order the messages were sent.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MessageCosts {
    pub messages: Vec<MessageCost>,
    /// Turns that ran before the first message in the log.
    pub turns_before_first: usize,
    pub cost_before_first_usd: f64,
}

/// Give each turn to the latest message sent at or before it.
///
/// The split goes by time alone. A subagent that is still running when the person sends another
/// message therefore counts toward the newer message. Messages that no turn followed are left out.
pub fn cost_by_message(messages: &[UserMessage], turns: &[TurnRecord]) -> MessageCosts {
    let mut ordered: Vec<&UserMessage> = messages.iter().collect();
    ordered.sort_by_key(|m| m.timestamp_ms);
    let mut costs: Vec<MessageCost> = ordered
        .iter()
        .map(|m| MessageCost {
            text: m.text.clone(),
            timestamp_ms: m.timestamp_ms,
            last_turn_ms: m.timestamp_ms,
            turns: 0,
            cost_usd: 0.0,
        })
        .collect();
    let mut out = MessageCosts::default();
    for turn in turns {
        let sent = ordered.partition_point(|m| m.timestamp_ms <= turn.timestamp_ms);
        match sent.checked_sub(1) {
            Some(i) => {
                costs[i].turns += 1;
                costs[i].cost_usd += turn.cost_usd;
                costs[i].last_turn_ms = costs[i].last_turn_ms.max(turn.timestamp_ms);
            }
            None => {
                out.turns_before_first += 1;
                out.cost_before_first_usd += turn.cost_usd;
            }
        }
    }
    costs.retain(|c| c.turns > 0);
    out.messages = costs;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::TokenCounts;

    fn message(timestamp_ms: i64, text: &str) -> UserMessage {
        UserMessage {
            timestamp_ms,
            text: text.into(),
        }
    }

    fn turn(timestamp_ms: i64, cost_usd: f64) -> TurnRecord {
        TurnRecord {
            session_key: "dev:claude:s1".into(),
            turn_id: format!("t{timestamp_ms}"),
            parent_turn_id: None,
            model: "model-a".into(),
            timestamp_ms,
            cwd: None,
            tokens: TokenCounts::default(),
            cost_usd,
            is_unpriced: false,
            duration_ms: None,
            is_sidechain: false,
            request_key: None,
        }
    }

    #[test]
    fn splits_every_turn_across_messages_and_reconciles_with_the_session() {
        let messages = [
            message(200, "second"),
            message(100, "first"),
            message(210, "sent before the agent replied"),
            message(900, "never answered"),
        ];
        let turns = [
            turn(50, 1.0),
            turn(100, 2.0),
            turn(150, 4.0),
            turn(220, 8.0),
        ];

        let costs = cost_by_message(&messages, &turns);

        let summary: Vec<_> = costs
            .messages
            .iter()
            .map(|m| (m.text.as_str(), m.turns, m.cost_usd, m.last_turn_ms))
            .collect();
        assert_eq!(
            summary,
            [
                ("first", 2, 6.0, 150),
                ("sent before the agent replied", 1, 8.0, 220)
            ]
        );
        assert_eq!(
            (costs.turns_before_first, costs.cost_before_first_usd),
            (1, 1.0)
        );
        let split: f64 = costs.messages.iter().map(|m| m.cost_usd).sum();
        let session: f64 = turns.iter().map(|t| t.cost_usd).sum();
        assert_eq!(split + costs.cost_before_first_usd, session);
    }
}
