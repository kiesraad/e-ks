//! Encrypted record journal for the browser build.
//!
//! The browser build keeps its stores in memory, in a wasm instance the
//! browser discards whenever the service worker goes idle. The journal is
//! what survives: every event is also written to it as an encrypted record,
//! the embedder (see `web/`) moves new records to durable storage after each
//! request, and hands all of them back on the next start.
//!
//! A record is an opaque `(key, value)` pair. The value is AES-256-GCM
//! ciphertext under a key derived from the embedder's secret, with the record
//! key as associated data, so a record cannot be moved to another key.

use std::{collections::BTreeMap, sync::Arc};

use parking_lot::Mutex;
use secrecy::SecretString;
use serde::{Serialize, de::DeserializeOwned};

use super::{StoreEvent, StreamId};
use crate::{AppError, ElectionConfig, crypto::EventCipher};

/// A journal record: its key and its encrypted value.
pub type Record = (String, Vec<u8>);

#[derive(Clone)]
pub struct Journal {
    inner: Arc<Inner>,
}

struct Inner {
    cipher: EventCipher,
    /// Records handed in at start that nothing has read back yet.
    stored: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Records written since the last [`Journal::take_pending`].
    pending: Mutex<Vec<Record>>,
}

impl std::fmt::Debug for Journal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Journal([REDACTED])")
    }
}

impl Journal {
    /// Open the journal over the `records` kept from earlier runs, which must
    /// have been written under the same `secret`.
    pub fn open(secret: &SecretString, records: impl IntoIterator<Item = Record>) -> Self {
        Self {
            inner: Arc::new(Inner {
                cipher: EventCipher::for_journal(secret),
                stored: Mutex::new(records.into_iter().collect()),
                pending: Mutex::new(Vec::new()),
            }),
        }
    }

    /// The records written since the last call, for the embedder to store.
    pub fn take_pending(&self) -> Vec<Record> {
        std::mem::take(&mut self.inner.pending.lock())
    }

    /// Write `value` under `key`, replacing what was there.
    pub fn put<T: Serialize>(&self, key: String, value: &T) -> Result<(), AppError> {
        let ciphertext = self.inner.cipher.encrypt(value, key.as_bytes())?;
        self.inner.pending.lock().push((key, ciphertext));
        Ok(())
    }

    /// Read back, once, the value kept under `key` from an earlier run.
    pub fn take<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, AppError> {
        let Some(ciphertext) = self.inner.stored.lock().remove(key) else {
            return Ok(None);
        };
        Ok(Some(self.inner.cipher.decrypt(ciphertext, key.as_bytes())?))
    }

    pub(super) fn put_event<E: Serialize>(
        &self,
        stream_id: StreamId,
        election: ElectionConfig,
        event: &StoreEvent<E>,
    ) -> Result<(), AppError> {
        let key = format!(
            "{}{:010}",
            event_prefix(stream_id, election),
            event.event_id
        );
        self.put(key, event)
    }

    /// The elections a stream has events for that nothing has read back yet.
    pub(super) fn elections(&self, stream_id: StreamId) -> Vec<ElectionConfig> {
        let prefix = format!("event/{stream_id}/");
        let stored = self.inner.stored.lock();
        let mut elections: Vec<ElectionConfig> = stored
            .range(prefix.clone()..)
            .map_while(|(key, _)| key.strip_prefix(&prefix))
            .filter_map(|rest| {
                let mut parts = rest.split('/');
                let (code, domain) = (parts.next()?, parts.next()?);
                ElectionConfig::from_code_and_domain(code, Some(domain).filter(|d| *d != "-"))
            })
            .collect();
        // The keys are sorted, so an election's events are adjacent.
        elections.dedup();
        elections
    }

    /// Read back, once, the events kept for a stream, in event order.
    pub(super) fn take_events<E: DeserializeOwned>(
        &self,
        stream_id: StreamId,
        election: ElectionConfig,
    ) -> Result<Vec<StoreEvent<E>>, AppError> {
        let prefix = event_prefix(stream_id, election);
        let keys: Vec<String> = self
            .inner
            .stored
            .lock()
            .range(prefix.clone()..)
            .take_while(|(key, _)| key.starts_with(&prefix))
            .map(|(key, _)| key.clone())
            .collect();

        let mut events = Vec::with_capacity(keys.len());
        for key in keys {
            events.extend(self.take(&key)?);
        }
        Ok(events)
    }
}

/// Key prefix of a stream's events. The zero-padded event id follows, so the
/// keys sort in event order.
fn event_prefix(stream_id: StreamId, election: ElectionConfig) -> String {
    format!(
        "event/{stream_id}/{}/{}/",
        election.code(),
        election.domain_code().unwrap_or("-")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::GENESIS_HASH;

    fn secret() -> SecretString {
        SecretString::from("journal-test-secret")
    }

    fn event(event_id: usize) -> StoreEvent<u32> {
        StoreEvent {
            event_id,
            payload: event_id as u32 * 10,
            created_at: jiff::Timestamp::UNIX_EPOCH,
            hash: GENESIS_HASH,
        }
    }

    #[test]
    fn events_survive_a_restart_in_order() -> Result<(), AppError> {
        let (stream, election) = (StreamId::new(), ElectionConfig::EK27);
        let journal = Journal::open(&secret(), []);
        // 10 sorts before 9 as text: the key must pad the id.
        for id in [9, 10] {
            journal.put_event(stream, election, &event(id))?;
        }
        journal.put_event(StreamId::new(), election, &event(1))?;

        let reopened = Journal::open(&secret(), journal.take_pending());
        assert_eq!(reopened.elections(stream), vec![election]);
        let ids: Vec<usize> = reopened
            .take_events::<u32>(stream, election)?
            .iter()
            .map(|event| event.event_id)
            .collect();

        assert_eq!(ids, vec![9, 10]);
        // Read back once: the store now holds them.
        assert!(reopened.take_events::<u32>(stream, election)?.is_empty());
        assert!(reopened.elections(stream).is_empty());
        assert!(journal.take_pending().is_empty());
        Ok(())
    }

    #[test]
    fn another_secret_cannot_read_the_records() -> Result<(), AppError> {
        let journal = Journal::open(&secret(), []);
        journal.put("locale".to_string(), &1u8)?;

        let other = Journal::open(&SecretString::from("other"), journal.take_pending());

        assert!(matches!(
            other.take::<u8>("locale"),
            Err(AppError::EventDecodeError(_))
        ));
        Ok(())
    }

    #[test]
    fn a_record_moved_to_another_key_is_refused() -> Result<(), AppError> {
        let journal = Journal::open(&secret(), []);
        journal.put("a".to_string(), &1u8)?;
        let moved = journal
            .take_pending()
            .into_iter()
            .map(|(_, value)| ("b".to_string(), value));

        let reopened = Journal::open(&secret(), moved);

        assert!(reopened.take::<u8>("b").is_err());
        Ok(())
    }
}
