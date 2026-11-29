use super::*;

/// What one tracker poll did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Polled {
    /// New task events queued.
    pub queued: usize,
    /// Events queued before, by an earlier poll.
    pub duplicates: usize,
}

impl Dispatcher {
    /// Asks the tracker for the task events since the stored cursor and queues
    /// them, as `receive` does for a webhook. The deliveries and the new
    /// cursor are written in one transaction: a failed write queues nothing
    /// and keeps the old cursor, so the next poll reads the same events
    /// again. Errors are tracker or store errors; nothing is queued then.
    pub fn poll(&self) -> Result<Polled> {
        let cursor: Option<String> = self
            .db()
            .query_row("SELECT cursor FROM poll_cursor WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        // The tracker call runs without the store lock.
        let found = self.tracker.poll(cursor.as_deref())?;
        let mut c = self.db();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now: Option<String> = tx
            .query_row("SELECT cursor FROM poll_cursor WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        ensure!(
            now == cursor,
            "the poll cursor moved during the poll; another poller shares this store"
        );
        let mut polled = Polled::default();
        for delivery in &found.deliveries {
            let Some(event) = Event::from(&delivery.event) else {
                continue;
            };
            // Namespaced so a polled ID can never equal a webhook body hash.
            let added = tx.execute(
                "INSERT OR IGNORE INTO deliveries (id, delivery, ticket, event, priority)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    format!("poll:{}", delivery.id),
                    delivery.id,
                    event.ticket(),
                    event.encode().to_string(),
                    event.priority()
                ],
            )?;
            if added == 1 {
                polled.queued += 1;
            } else {
                polled.duplicates += 1;
            }
        }
        tx.execute(
            "INSERT INTO poll_cursor (id, cursor) VALUES (1, ?1)
             ON CONFLICT (id) DO UPDATE SET cursor = excluded.cursor",
            [&found.cursor],
        )?;
        tx.commit()?;
        Ok(polled)
    }
}
