//! GitLab line codes use the diff parser's old and new cursor positions,
//! including the cursor on the absent side of an addition or removal.
use crate::GitLabForge;
use perch_core::{DiffRefs, ItemKind, Side, SubjectKey};
use perch_forge::{DiffAnchor, ForgeError, InlineCommentDraft};
use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Version {
    id: u64,
    base_commit_sha: String,
    start_commit_sha: String,
    head_commit_sha: String,
}
#[derive(Deserialize)]
struct VersionDetail {
    diffs: Vec<FileDiff>,
}
#[derive(Deserialize)]
struct FileDiff {
    old_path: String,
    new_path: String,
    diff: Option<String>,
}

impl VersionDetail {
    fn file(&self, anchor: &DiffAnchor) -> Result<&FileDiff, ForgeError> {
        let mut matching = self.diffs.iter().filter(|file| {
            file.new_path == anchor.path
                && anchor
                    .old_path
                    .as_ref()
                    .is_none_or(|old| *old == file.old_path)
        });
        let file = matching
            .next()
            .ok_or_else(|| invalid("file is absent from the selected diff version"))?;
        if matching.next().is_some() {
            return Err(invalid(
                "file name is ambiguous in the selected diff version",
            ));
        }
        Ok(file)
    }
}

fn sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|c| c.is_ascii_hexdigit())
}
fn invalid(reason: &str) -> ForgeError {
    ForgeError::InvalidRequest(format!("invalid GitLab diff anchor: {reason}"))
}

#[derive(Clone, Copy)]
struct Point {
    old: Option<u32>,
    new: Option<u32>,
    cursors: (u32, u32),
}

impl FileDiff {
    fn point(&self, side: Side, line: u32) -> Result<Point, ForgeError> {
        let (mut old, mut new) = (0u32, 0u32);
        let mut inside = false;
        let patch = self
            .diff
            .as_deref()
            .ok_or_else(|| invalid("GitLab omitted the patch for the selected file"))?;
        for row in patch.lines() {
            if row.starts_with("@@ ") {
                let mut components = row.split_whitespace().skip(1);
                let start = |s: Option<&str>, prefix| {
                    s.and_then(|s| s.strip_prefix(prefix))
                        .and_then(|s| s.split(',').next())
                        .and_then(|s| s.parse::<u32>().ok())
                        .ok_or_else(|| invalid("invalid unified diff header"))
                };
                old = start(components.next(), '-')?;
                new = start(components.next(), '+')?;
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            let (has_old, has_new) = match row.as_bytes().first() {
                Some(b' ') => (true, true),
                Some(b'+') => (false, true),
                Some(b'-') => (true, false),
                _ => continue,
            };
            let point = Point {
                old: has_old.then_some(old),
                new: has_new.then_some(new),
                cursors: (old, new),
            };
            if (side == Side::Left && point.old == Some(line))
                || (side == Side::Right && point.new == Some(line))
            {
                return Ok(point);
            }
            if has_old {
                old = old.saturating_add(1);
            }
            if has_new {
                new = new.saturating_add(1);
            }
        }
        Err(invalid("line is absent from the selected diff version"))
    }
}

fn point(
    side: Side,
    line: u32,
    opposite: Option<u32>,
    diff: Option<&FileDiff>,
) -> Result<Point, ForgeError> {
    if line == 0 || opposite == Some(0) {
        return Err(invalid("line must be positive"));
    }
    if let Some(diff) = diff {
        let actual = diff.point(side, line)?;
        let other = if side == Side::Left {
            actual.new
        } else {
            actual.old
        };
        if opposite.is_some() && opposite != other {
            return Err(invalid("context coordinates do not match diff"));
        }
        return Ok(actual);
    }
    let (old, new) = if side == Side::Left {
        (Some(line), opposite)
    } else {
        (opposite, Some(line))
    };
    Ok(Point {
        old,
        new,
        cursors: (old.unwrap_or_default(), new.unwrap_or_default()),
    })
}
fn set_lines(value: &mut Value, point: Point) {
    if let Some(old) = point.old {
        value["old_line"] = json!(old);
    }
    if let Some(new) = point.new {
        value["new_line"] = json!(new);
    }
}
fn range_point(point: Point, path_hash: &str) -> Value {
    let mut result = json!({"line_code":format!("{path_hash}_{}_{}",point.cursors.0, point.cursors.1),
        "type": match (point.old,point.new){(Some(_),None)=>Some("old"),(None,Some(_))=>Some("new"),_=>None}});
    set_lines(&mut result, point);
    result
}
fn position(
    anchor: &DiffAnchor,
    refs: &DiffRefs,
    diff: Option<&FileDiff>,
) -> Result<Value, ForgeError> {
    let old_path = diff
        .map(|d| d.old_path.as_str())
        .or(anchor.old_path.as_deref())
        .ok_or_else(|| invalid("missing old file path"))?;
    if anchor.path.is_empty() || old_path.is_empty() {
        return Err(invalid("missing file path"));
    }
    let mut result = json!({"base_sha":refs.base_sha,"start_sha":refs.start_sha,"head_sha":refs.head_sha,
        "old_path":old_path,"new_path":anchor.path,"position_type":if anchor.line.is_some() {"text"} else {"file"}});
    let Some(end) = anchor.line else {
        return Ok(result);
    };
    // A version can omit the patch for a large file. When both coordinates
    // were supplied, its path metadata suffices even outside a displayed hunk.
    let line_diff = diff.filter(|_| {
        anchor.opposite_line.is_none()
            || (anchor.start_line.is_some() && anchor.start_opposite_line.is_none())
    });
    let end_point = point(anchor.side, end, anchor.opposite_line, line_diff)?;
    set_lines(&mut result, end_point);
    if let Some(start) = anchor.start_line {
        let start_side = anchor.start_side.unwrap_or(anchor.side);
        if start_side == anchor.side && start > end {
            return Err(invalid("range ends before its start"));
        }
        let start_point = point(start_side, start, anchor.start_opposite_line, line_diff)?;
        let hash = digest(&SHA1_FOR_LEGACY_USE_ONLY, anchor.path.as_bytes())
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        result["line_range"] =
            json!({"start":range_point(start_point,&hash),"end": range_point(end_point,&hash)});
    }
    Ok(result)
}

impl GitLabForge {
    pub(super) async fn positions(
        &self,
        key: &SubjectKey,
        drafts: &[InlineCommentDraft],
        commit: &str,
        verdict: bool,
    ) -> Result<(Vec<Value>, String), ForgeError> {
        let url = self.subject_url(key)?;
        if key.kind != ItemKind::PullRequest {
            return Err(invalid("requires a merge request"));
        }
        if drafts.is_empty() && !verdict {
            return Ok((Vec::new(), commit.into()));
        }
        for draft in drafts {
            let anchor = &draft.anchor;
            if anchor.line.is_none()
                && (anchor.start_line.is_some() || anchor.opposite_line.is_some())
            {
                return Err(invalid("file comment has line coordinates"));
            }
            if anchor.start_line.is_none()
                && (anchor.start_side.is_some() || anchor.start_opposite_line.is_some())
            {
                return Err(invalid("range start fields require a start line"));
            }
        }
        // Check the current head once for the entire submission, including
        // anchors restored from an older local review session.
        let mr = self.fetch_mr_raw(key).await?;
        let refs = mr.diff_refs.as_ref();
        let head = mr
            .sha
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| refs.map(|r| r.head_sha.as_str()))
            .ok_or_else(|| invalid("missing head SHA"))?;
        if !sha(head) {
            return Err(invalid("invalid head SHA"));
        }
        if !commit.is_empty() && !head.eq_ignore_ascii_case(commit) {
            return Err(ForgeError::Conflict(
                "GitLab merge request head changed".into(),
            ));
        }
        if drafts.is_empty() {
            return Ok((Vec::new(), head.into()));
        }
        let refs = refs.ok_or_else(|| {
            invalid("GitLab has not returned full base, start, and head diff refs")
        })?;
        if !sha(&refs.base_sha)
            || !sha(&refs.start_sha)
            || !refs.head_sha.eq_ignore_ascii_case(head)
        {
            return Err(invalid("incomplete or mismatched diff refs"));
        }
        let needs_diff = |a: &DiffAnchor| {
            a.old_path.is_none()
                || (a.line.is_some() && a.opposite_line.is_none())
                || (a.start_line.is_some() && a.start_opposite_line.is_none())
        };
        let detail = if drafts.iter().any(|d| needs_diff(&d.anchor)) {
            let versions: Vec<Version> = self.all_pages(&format!("{url}/versions")).await?;
            let selected = versions
                .into_iter()
                .find(|v| {
                    v.base_commit_sha == refs.base_sha
                        && v.start_commit_sha == refs.start_sha
                        && v.head_commit_sha == refs.head_sha
                })
                .ok_or_else(|| {
                    ForgeError::Conflict("GitLab diff version no longer available".into())
                })?;
            Some(
                self.http
                    .get_json::<VersionDetail>(&format!("{url}/versions/{}", selected.id))
                    .await?,
            )
        } else {
            None
        };
        let mut values = Vec::new();
        for draft in drafts {
            let a = &draft.anchor;
            if (!a.commit_sha.is_empty() && !a.commit_sha.eq_ignore_ascii_case(head))
                || a.diff_refs.as_ref().is_some_and(|r| r != refs)
            {
                return Err(ForgeError::Conflict(
                    "GitLab review anchors belong to different revisions".into(),
                ));
            }
            let diff = detail
                .as_ref()
                .filter(|_| needs_diff(a))
                .map(|d| d.file(a))
                .transpose()?;
            values.push(position(a, refs, diff)?);
        }
        Ok((values, head.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn range_uses_the_renamed_files_hash_and_both_diff_cursors() {
        let refs = DiffRefs {
            base_sha: "a".repeat(40),
            start_sha: "b".repeat(40),
            head_sha: "c".repeat(40),
        };
        let diff = FileDiff {
            old_path: "before.txt".into(),
            new_path: "after.txt".into(),
            diff: Some(
                "@@ -4,3 +4,4 @@
 context
-old
+new
+extra
 context
"
                .into(),
            ),
        };
        let a = DiffAnchor {
            path: diff.new_path.clone(),
            old_path: Some(diff.old_path.clone()),
            side: Side::Right,
            line: Some(7),
            start_line: Some(5),
            start_side: Some(Side::Left),
            opposite_line: Some(6),
            start_opposite_line: None,
            commit_sha: refs.head_sha.clone(),
            diff_refs: Some(refs.clone()),
        };
        let value = position(&a, &refs, Some(&diff)).unwrap();
        assert_eq!(value["old_path"], "before.txt");
        assert_eq!(value["new_path"], "after.txt");
        assert_eq!(value["old_line"], 6);
        assert_eq!(value["new_line"], 7);
        assert_eq!(
            value["line_range"]["start"],
            json!({"line_code":"fa92400d139b4287a944a029f25bd469b99d410a_5_5","type":"old","old_line":5})
        );
        assert_eq!(
            value["line_range"]["end"],
            json!({"line_code":"fa92400d139b4287a944a029f25bd469b99d410a_6_7","type":null,"old_line":6,"new_line":7})
        );
        let mut added = a;
        added.start_side = Some(Side::Right);
        let value = position(&added, &refs, Some(&diff)).unwrap();
        assert_eq!(
            value["line_range"]["start"],
            json!({"line_code":"fa92400d139b4287a944a029f25bd469b99d410a_6_5","type":"new","new_line":5})
        );
    }

    #[test]
    fn ambiguous_renames_require_an_explicit_old_path() {
        let detail = VersionDetail {
            diffs: ["first.txt", "second.txt"]
                .into_iter()
                .map(|path| FileDiff {
                    old_path: path.into(),
                    new_path: "same.txt".into(),
                    diff: None,
                })
                .collect(),
        };
        let mut anchor = DiffAnchor {
            path: "same.txt".into(),
            old_path: None,
            side: Side::Right,
            line: None,
            start_line: None,
            start_side: None,
            opposite_line: None,
            start_opposite_line: None,
            commit_sha: String::new(),
            diff_refs: None,
        };
        assert!(matches!(
            detail.file(&anchor),
            Err(ForgeError::InvalidRequest(_))
        ));
        anchor.old_path = Some("second.txt".into());
        assert_eq!(detail.file(&anchor).unwrap().old_path, "second.txt");
    }
}
