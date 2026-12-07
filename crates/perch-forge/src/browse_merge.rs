//! Merge independent, ordered search streams without losing a partially consumed page.

use std::collections::{HashSet, VecDeque};
use std::future::Future;

use futures_util::stream::{self, StreamExt, TryStreamExt};
use perch_core::SearchHit;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{BrowsePage, BrowseQuery, ForgeError};

#[derive(Clone, Default, Serialize, Deserialize)]
struct Position {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    discovery_limited: bool,
    cursor: Option<String>,
    skip: usize,
    done: bool,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    binding: String,
    streams: Vec<Position>,
}

#[derive(Default)]
struct Stream {
    position: Position,
    rows: VecDeque<SearchHit>,
    next: Option<String>,
    visited: HashSet<Option<String>>,
}

impl Stream {
    async fn fill<F, Fut>(&mut self, index: usize, fetch: &F) -> Result<(), ForgeError>
    where
        F: Fn(usize, Option<String>) -> Fut,
        Fut: Future<Output = Result<BrowsePage, ForgeError>>,
    {
        while !self.position.done && self.rows.is_empty() {
            let cursor = self.position.cursor.clone();
            if !self.visited.insert(cursor.clone()) {
                return Err(ForgeError::Decode("browse cursor repeated".into()));
            }
            let page = fetch(index, cursor).await?;
            self.position.discovery_limited |= page.discovery_limited;
            self.rows = page.hits.into_iter().skip(self.position.skip).collect();
            self.next = page.next_cursor;
            if self.rows.is_empty() {
                self.advance();
            }
        }
        Ok(())
    }

    fn advance(&mut self) {
        self.position.cursor = self.next.take();
        self.position.done = self.position.cursor.is_none();
        self.position.skip = 0;
    }
}

/// Each stream returns rows in the requested sort order. The opaque cursor records
/// provider cursors and the already emitted prefix of each provider page. Callers
/// bind it to the ordered stream identities and any account/routing revision.
pub async fn merge_browse_pages<F, Fut>(
    query: &BrowseQuery,
    cursor: Option<&str>,
    binding: &impl Serialize,
    count: usize,
    fetch: F,
) -> Result<BrowsePage, ForgeError>
where
    F: Fn(usize, Option<String>) -> Fut + Sync,
    Fut: Future<Output = Result<BrowsePage, ForgeError>>,
{
    let limit = query.page_size()? as usize;
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &(query, binding))
        .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
    let binding = format!("{:x}", digest.finalize());
    let positions = if let Some(raw) = cursor {
        let value: Cursor = serde_json::from_str(raw)
            .map_err(|_| ForgeError::InvalidRequest("invalid browse cursor".into()))?;
        if value.binding != binding
            || value.streams.len() != count
            || value.streams.iter().any(|p| p.skip > 100)
        {
            return Err(ForgeError::InvalidRequest(
                "browse cursor belongs to a different search or account".into(),
            ));
        }
        value.streams
    } else {
        vec![Position::default(); count]
    };
    let mut streams: Vec<_> = stream::iter(positions.into_iter().enumerate())
        .map(|(i, position)| {
            let fetch = &fetch;
            async move {
                let mut s = Stream {
                    position,
                    ..Default::default()
                };
                s.fill(i, fetch).await?;
                Ok::<_, ForgeError>(s)
            }
        })
        .buffered(8)
        .try_collect()
        .await?;
    let mut hits = Vec::with_capacity(limit);
    while hits.len() < limit {
        let Some(i) = streams
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i, s.rows.front()?)))
            .min_by(|(_, a), (_, b)| query.sort.compare(a, b))
            .map(|(i, _)| i)
        else {
            break;
        };
        let s = &mut streams[i];
        if let Some(row) = s.rows.pop_front() {
            hits.push(row);
        }
        s.position.skip += 1;
        if s.rows.is_empty() {
            s.advance();
            if hits.len() < limit {
                s.fill(i, &fetch).await?;
            }
        }
    }
    let discovery_limited = streams.iter().any(|s| s.position.discovery_limited);
    let next_cursor = if streams.iter().all(|s| s.position.done) {
        None
    } else {
        Some(
            serde_json::to_string(&Cursor {
                binding,
                streams: streams.into_iter().map(|s| s.position).collect(),
            })
            .map_err(|e| ForgeError::Decode(e.to_string()))?,
        )
    };
    Ok(BrowsePage {
        hits,
        next_cursor,
        discovery_limited,
    })
}
