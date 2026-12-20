//! The evidence file: one SQLite file per set of books that is only ever added
//! to. It keeps every response the app received, byte for byte, with its
//! SHA-256 fingerprint, and every decision as a dated record. The database
//! refuses changes and deletions, and each record carries the fingerprint of
//! the one before it, so a change made around the database (by editing the file
//! itself) breaks the chain and [`Evidence::verify`] shows where.
//!
//! The record of a response is also the download log: what was asked (with any
//! key stripped), from where, when, and the fingerprint that came back.

use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

/// What a record is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A response to a request whose answer can't change, such as a list of
    /// transactions up to a finalized block. Kept once per request and never
    /// fetched again.
    Response,
    /// A reading that depends on when it was taken, such as the latest
    /// finalized block. Kept every time.
    Snapshot,
    /// Something the app or the user decided, such as adding a wallet.
    Decision,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Response => "response",
            Kind::Snapshot => "snapshot",
            Kind::Decision => "decision",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: i64,
    pub kind: String,
    pub at: DateTime<Utc>,
    pub source: String,
    pub request: String,
    pub body: Vec<u8>,
    pub body_sha256: String,
    pub prev_hash: String,
    pub record_hash: String,
}

#[derive(Debug)]
pub enum Error {
    Db(rusqlite::Error),
    /// The chain is broken at this record: it, or one before it, was changed.
    Broken {
        seq: i64,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Db(e) => write!(f, "evidence file: {e}"),
            Error::Broken { seq } => write!(
                f,
                "evidence file: the chain of fingerprints breaks at record {seq}, so it or an earlier record was changed"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Db(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS records (
    seq          INTEGER PRIMARY KEY,
    kind         TEXT NOT NULL,
    at           TEXT NOT NULL,
    source       TEXT NOT NULL,
    request      TEXT NOT NULL,
    body         BLOB NOT NULL,
    body_sha256  TEXT NOT NULL,
    prev_hash    TEXT NOT NULL,
    record_hash  TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS one_response_per_request
    ON records(source, request) WHERE kind = 'response';
CREATE INDEX IF NOT EXISTS by_source_request ON records(source, request);
CREATE TRIGGER IF NOT EXISTS records_no_update BEFORE UPDATE ON records
    BEGIN SELECT RAISE(ABORT, 'evidence records cannot be changed'); END;
CREATE TRIGGER IF NOT EXISTS records_no_delete BEFORE DELETE ON records
    BEGIN SELECT RAISE(ABORT, 'evidence records cannot be deleted'); END;
";

pub struct Evidence {
    conn: Connection,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The fingerprint of a record: every field, each with its length in front so
/// no two different records can produce the same text.
fn record_hash(
    prev_hash: &str,
    seq: i64,
    kind: &str,
    at: &str,
    source: &str,
    request: &str,
    body_sha256: &str,
) -> String {
    let mut h = Sha256::new();
    for field in [
        prev_hash,
        &seq.to_string(),
        kind,
        at,
        source,
        request,
        body_sha256,
    ] {
        h.update((field.len() as u64).to_be_bytes());
        h.update(field.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Evidence {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    /// Adds a record and returns it. A second response to the same request is
    /// refused by the database; ask [`Evidence::response`] first.
    pub fn add(&self, kind: Kind, source: &str, request: &str, body: &[u8]) -> Result<Record> {
        let tx = self.conn.unchecked_transaction()?;
        let last: Option<(i64, String)> = tx
            .query_row(
                "SELECT seq, record_hash FROM records ORDER BY seq DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (seq, prev_hash) = match last {
            Some((s, h)) => (s + 1, h),
            None => (1, GENESIS.to_string()),
        };
        let at = Utc::now();
        let at_text = at.to_rfc3339_opts(SecondsFormat::Millis, true);
        let body_sha256 = sha256_hex(body);
        let kind_text = kind.as_str();
        let hash = record_hash(
            &prev_hash,
            seq,
            kind_text,
            &at_text,
            source,
            request,
            &body_sha256,
        );
        tx.execute(
            "INSERT INTO records (seq, kind, at, source, request, body, body_sha256, prev_hash, record_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![seq, kind_text, at_text, source, request, body, body_sha256, prev_hash, hash],
        )?;
        tx.commit()?;
        Ok(Record {
            seq,
            kind: kind_text.to_string(),
            at,
            source: source.to_string(),
            request: request.to_string(),
            body: body.to_vec(),
            body_sha256,
            prev_hash,
            record_hash: hash,
        })
    }

    /// The saved response to a request, if it was ever fetched.
    pub fn response(&self, source: &str, request: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT body FROM records WHERE kind = 'response' AND source = ?1 AND request = ?2",
                params![source, request],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Every record of a kind from a source whose request starts with
    /// `prefix`, oldest first.
    pub fn find(&self, kind: Kind, source: &str, prefix: &str) -> Result<Vec<Record>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, kind, at, source, request, body, body_sha256, prev_hash, record_hash
             FROM records WHERE kind = ?1 AND source = ?2 AND substr(request, 1, ?3) = ?4
             ORDER BY seq",
        )?;
        let rows = stmt.query_map(
            params![kind.as_str(), source, prefix.len() as i64, prefix],
            read_record,
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The most recent record of a kind for a request, such as the last sync.
    pub fn latest(&self, kind: Kind, source: &str, request: &str) -> Result<Option<Record>> {
        Ok(self
            .conn
            .query_row(
                "SELECT seq, kind, at, source, request, body, body_sha256, prev_hash, record_hash
                 FROM records WHERE kind = ?1 AND source = ?2 AND request = ?3
                 ORDER BY seq DESC LIMIT 1",
                params![kind.as_str(), source, request],
                read_record,
            )
            .optional()?)
    }

    /// The chain's head: the last record's sequence number and fingerprint.
    pub fn head(&self) -> Result<Option<(i64, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT seq, record_hash FROM records ORDER BY seq DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// The fingerprint of record `seq`, if the file holds it.
    pub fn record_hash(&self, seq: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT record_hash FROM records WHERE seq = ?1",
                params![seq],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn count(&self) -> Result<u64> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM records", [], |r| r.get(0))?;
        Ok(n as u64)
    }

    pub fn count_kind(&self, kind: Kind, source: &str, prefix: &str) -> Result<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM records WHERE kind = ?1 AND source = ?2 AND substr(request, 1, ?3) = ?4",
            params![kind.as_str(), source, prefix.len() as i64, prefix],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    /// Walks the whole chain: every body matches its fingerprint and every
    /// record's fingerprint matches its fields and the record before it.
    pub fn verify(&self) -> Result<u64> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, kind, at, source, request, body, body_sha256, prev_hash, record_hash
             FROM records ORDER BY seq",
        )?;
        let mut prev = GENESIS.to_string();
        let mut expected_seq = 1;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let r = read_record(row)?;
            let at_text = r.at.to_rfc3339_opts(SecondsFormat::Millis, true);
            let ok = r.seq == expected_seq
                && r.prev_hash == prev
                && sha256_hex(&r.body) == r.body_sha256
                && record_hash(
                    &r.prev_hash,
                    r.seq,
                    &r.kind,
                    &at_text,
                    &r.source,
                    &r.request,
                    &r.body_sha256,
                ) == r.record_hash;
            if !ok {
                return Err(Error::Broken { seq: r.seq });
            }
            prev = r.record_hash;
            expected_seq += 1;
        }
        Ok((expected_seq - 1) as u64)
    }
}

fn read_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<Record> {
    let at_text: String = r.get(2)?;
    let at = DateTime::parse_from_rfc3339(&at_text)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
        })?;
    Ok(Record {
        seq: r.get(0)?,
        kind: r.get(1)?,
        at,
        source: r.get(3)?,
        request: r.get(4)?,
        body: r.get(5)?,
        body_sha256: r.get(6)?,
        prev_hash: r.get(7)?,
        record_hash: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_responses_once_and_finds_them() {
        let ev = Evidence::in_memory().unwrap();
        ev.add(Kind::Response, "blockscout", "txlist a=1", b"[1]")
            .unwrap();
        ev.add(Kind::Response, "blockscout", "txlist a=2", b"[2]")
            .unwrap();
        ev.add(Kind::Response, "drpc", "eth_call x", b"0x01")
            .unwrap();
        assert_eq!(
            ev.response("blockscout", "txlist a=2").unwrap().as_deref(),
            Some(&b"[2]"[..])
        );
        assert_eq!(ev.response("blockscout", "txlist a=3").unwrap(), None);
        assert!(
            ev.add(Kind::Response, "blockscout", "txlist a=1", b"[9]")
                .is_err()
        );
        assert_eq!(
            ev.find(Kind::Response, "blockscout", "txlist ")
                .unwrap()
                .len(),
            2
        );
        assert_eq!(ev.verify().unwrap(), 3);
    }

    #[test]
    fn snapshots_and_decisions_repeat() {
        let ev = Evidence::in_memory().unwrap();
        ev.add(Kind::Snapshot, "drpc", "finalized", b"100").unwrap();
        ev.add(Kind::Snapshot, "drpc", "finalized", b"200").unwrap();
        let last = ev
            .latest(Kind::Snapshot, "drpc", "finalized")
            .unwrap()
            .unwrap();
        assert_eq!(last.body, b"200");
        assert_eq!(last.seq, 2);
    }

    #[test]
    fn refuses_changes_and_deletions() {
        let ev = Evidence::in_memory().unwrap();
        ev.add(Kind::Decision, "user", "wallet", b"{}").unwrap();
        assert!(
            ev.conn
                .execute("UPDATE records SET body = x'00'", [])
                .is_err()
        );
        assert!(ev.conn.execute("DELETE FROM records", []).is_err());
    }

    #[test]
    fn a_change_around_the_database_breaks_the_chain() {
        let ev = Evidence::in_memory().unwrap();
        for i in 0..3 {
            ev.add(
                Kind::Response,
                "s",
                &format!("r{i}"),
                format!("{i}").as_bytes(),
            )
            .unwrap();
        }
        // Someone edits the file directly, going around the database's refusal.
        ev.conn
            .execute_batch(
                "DROP TRIGGER records_no_update;
                 UPDATE records SET body = x'39' WHERE seq = 2;",
            )
            .unwrap();
        match ev.verify() {
            Err(Error::Broken { seq }) => assert_eq!(seq, 2),
            other => panic!("expected a broken chain, got {other:?}"),
        }
    }
}
