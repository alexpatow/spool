//! Where a source's rows are now, for a source that keeps its own copy of
//! what Spool decided.
//!
//! A row's record changes identity only by a changeset: a match run places
//! it, a reviewer settles it, a merge takes it along to the survivor, a
//! split or a move takes it elsewhere, a retraction takes it out. Each such
//! change opens or closes a row of `spool.membership` at the changeset's
//! position, so the rows whose place changed after a position are those
//! with a membership row opened or closed after it. A row is named by its
//! key: when the row changed between loads its records are versions of
//! one thing, and the place given is its latest version's.

use duckdb::vtab::arrow::ArrowBatchRegistration;
use duckdb::{Connection, params};
use serde::{Deserialize, Serialize};
use spool_core::{EntityType, IdentityId, RecordId, Seq};

use super::entity_type;
use crate::batch::{Column, build_batch};
use crate::error::Result;
use crate::store::{parse_stored, read_head};

/// A row of a source and where it is now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RowPlacement {
    /// The row's key in its source.
    pub key: String,
    /// The row's latest version.
    pub record: RecordId,
    pub entity_type: EntityType,
    /// The identity the row is in, when it is in one.
    pub identity: Option<IdentityId>,
    pub state: RowState,
    /// The first changeset after the position asked from that changed
    /// where the row is.
    pub changed: Seq,
}

/// Whether a row is in an identity, and if not, why not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RowState {
    /// In an identity.
    Placed,
    /// In none, while a review item asks where it goes.
    InReview,
    /// In none, and nothing asks: a review of it was dismissed.
    Unplaced,
    /// Taken back by its source.
    Retracted,
}

/// The rows of a source whose place changed after a position, each once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RowPlacementPage {
    pub placements: Vec<RowPlacement>,
    /// Every change through this position is in this page or an earlier
    /// one: the position to ask from next. A page ends between changesets,
    /// never within one, so one changeset that moved more rows than were
    /// asked for comes whole.
    pub through: Seq,
    /// The position of the last committed changeset. The source has seen
    /// every change once `through` is `head`.
    pub head: Seq,
}

/// The keys of `source` whose rows changed place after `after` and no later
/// than `head`, with the first changeset that did, in that order.
const TOUCHED: &str = "
    WITH version AS (
        SELECT record_id, source_key FROM spool.record WHERE source_id = ?
    ), change AS (
        SELECT v.source_key, m.from_seq AS seq
        FROM version v JOIN spool.membership m ON m.record_id = v.record_id
        UNION ALL
        SELECT v.source_key, m.to_seq
        FROM version v JOIN spool.membership m ON m.record_id = v.record_id
        WHERE m.to_seq IS NOT NULL
    )
    SELECT source_key, min(seq) AS first_seq
    FROM change
    WHERE seq > ? AND seq <= ?
    GROUP BY source_key
    ORDER BY first_seq, source_key";

/// Where each key of `source` in the batch is now: its latest version, that
/// record's identity, and whether a retraction or a review stands.
const PLACED: &str = "
    SELECT r.source_key, r.record_id::VARCHAR, r.entity_type, m.identity_id::VARCHAR,
           EXISTS (SELECT 1 FROM spool.retraction t
                   WHERE t.record_id = r.record_id AND t.restored_run IS NULL),
           EXISTS (SELECT 1 FROM spool.review_open o
                   WHERE list_contains(o.record_ids, r.record_id)),
           k.first_seq
    FROM arrow(?) k
    JOIN spool.record r ON r.source_id = ? AND r.source_key = k.source_key
    LEFT JOIN spool.membership_current m ON m.record_id = r.record_id
    WHERE NOT EXISTS (SELECT 1 FROM spool.record later WHERE later.supersedes = r.record_id)
    ORDER BY k.first_seq, r.source_key";

/// The rows of `source` whose place changed after `after`, oldest change
/// first: at most `limit`, unless one changeset alone moved more.
pub(crate) fn placements(
    conn: &Connection,
    source: &str,
    after: Seq,
    limit: u64,
) -> Result<RowPlacementPage> {
    let head = read_head(conn)?;
    let mut statement = conn.prepare(TOUCHED)?;
    let touched: Vec<(String, i64)> = statement
        .query_map(
            params![source, stored_seq(after), stored_seq(head)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
        .collect::<duckdb::Result<_>>()?;
    let (taken, through) = cut_page(&touched, limit, head);
    if taken.is_empty() {
        return Ok(RowPlacementPage {
            placements: Vec::new(),
            through,
            head,
        });
    }
    let staged = build_batch(vec![
        (
            "source_key",
            Column::Text(taken.iter().map(|(key, _)| Some(key.clone())).collect()),
        ),
        (
            "first_seq",
            Column::Integer(taken.iter().map(|(_, seq)| *seq).collect()),
        ),
    ])?;
    let mut statement = conn.prepare(PLACED)?;
    let mut rows = statement.query(params![&ArrowBatchRegistration::new(staged), source])?;
    let mut placements = Vec::with_capacity(taken.len());
    while let Some(row) = rows.next()? {
        let identity: Option<IdentityId> = row
            .get::<_, Option<String>>(3)?
            .as_deref()
            .map(parse_stored)
            .transpose()?;
        let (retracted, in_review): (bool, bool) = (row.get(4)?, row.get(5)?);
        placements.push(RowPlacement {
            key: row.get(0)?,
            record: parse_stored(&row.get::<_, String>(1)?)?,
            entity_type: entity_type(row.get(2)?)?,
            state: match identity {
                Some(_) => RowState::Placed,
                None if retracted => RowState::Retracted,
                None if in_review => RowState::InReview,
                None => RowState::Unplaced,
            },
            identity,
            changed: Seq(row.get::<_, i64>(6)?.unsigned_abs()),
        });
    }
    Ok(RowPlacementPage {
        placements,
        through,
        head,
    })
}

/// The first keys of `touched`, which is in order of first change, that a
/// page of at most `limit` takes whole changesets of, and the last position
/// they cover: `head` when they all fit, else the position before the
/// first changeset that would not fit, or that first changeset alone when
/// even it does not.
fn cut_page(touched: &[(String, i64)], limit: u64, head: Seq) -> (&[(String, i64)], Seq) {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let Some((_, left_out)) = touched.get(limit) else {
        return (touched, head);
    };
    let first = touched[0].1;
    let last = if *left_out == first {
        first
    } else {
        left_out - 1
    };
    let end = touched.partition_point(|(_, seq)| *seq <= last);
    (&touched[..end], Seq(last.unsigned_abs()))
}

fn stored_seq(seq: Seq) -> i64 {
    i64::try_from(seq.0).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touched(seqs: &[i64]) -> Vec<(String, i64)> {
        seqs.iter()
            .enumerate()
            .map(|(index, seq)| (format!("k{index}"), *seq))
            .collect()
    }

    #[test]
    fn a_page_ends_between_changesets() {
        let all = touched(&[3, 3, 4, 5, 5, 5]);
        assert_eq!(cut_page(&all, 10, Seq(9)), (&all[..], Seq(9)));
        assert_eq!(cut_page(&all, 4, Seq(9)), (&all[..3], Seq(4)));
        assert_eq!(cut_page(&all, 3, Seq(9)), (&all[..3], Seq(4)));
        assert_eq!(cut_page(&all, 1, Seq(9)), (&all[..2], Seq(3)));
        assert_eq!(cut_page(&[], 1, Seq(9)), (&[][..], Seq(9)));
    }
}
