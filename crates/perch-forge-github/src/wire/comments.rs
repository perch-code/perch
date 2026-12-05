pub use perch_core::comments::*;
use perch_core::ReviewComment;

/// What a comment on lines outside a pull request's diff says when it
/// goes on the lines' file, which GitHub takes where it refuses the
/// lines: a permalink to the lines on a line of its own, which GitHub
/// draws as the code, then `body`. `repo_url` is the repository's page;
/// `commit` and `path` name the blob the lines count in, the head's for
/// the head side and the merge base's for the base side. Perch reads the
/// lines back from the link, `file_comment_anchor`.
pub fn file_comment_body(
    repo_url: &str,
    commit: &str,
    path: &str,
    start_line: u32,
    line: u32,
    body: &str,
) -> String {
    let lines = if start_line == line {
        format!("L{line}")
    } else {
        format!("L{start_line}-L{line}")
    };
    format!(
        "{}/blob/{commit}/{}#{lines}\n\n{body}",
        repo_url.trim_end_matches('/'),
        encoded_file_path(path)
    )
}

/// Recover a file comment's anchor from its GitHub permalink.
pub fn file_comment_anchor<'a>(
    comment: &'a ReviewComment,
    head: &str,
) -> Option<(Anchor, &'a str)> {
    let (repo, _) = comment.html_url.rsplit_once("/pull/")?;
    anchor_from_permalink(comment, head, &format!("{repo}/blob/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use perch_core::Reactions;
    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn comment(id: u64, reply_to: Option<u64>, at_s: &str) -> ReviewComment {
        ReviewComment {
            id,
            remote_id: None,
            handle: Some(perch_core::RemoteHandle::new(format!("PRRC_{id}"))),
            reply_handle: None,
            pull_request_review_id: Some(9),
            in_reply_to_id: reply_to,
            user: format!("u{id}"),
            user_avatar_url: String::new(),
            body: format!("c{id}"),
            path: "a.rs".into(),
            line: Some(41),
            original_line: Some(40),
            start_line: None,
            original_start_line: None,
            diff_hunk: "@@ -40,3 +40,3 @@".into(),
            side: Side::Right,
            start_side: None,
            commit_id: "head".into(),
            original_commit_id: "orig".into(),
            created_at: at(at_s),
            updated_at: None,
            html_url: format!("https://github.com/a/b/pull/1#discussion_r{id}"),
            reactions: Reactions::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        }
    }

    fn discussion(comments: Vec<ReviewComment>) -> perch_core::Discussion {
        perch_core::Discussion {
            review_comments: comments,
            ..perch_core::Discussion::default()
        }
    }

    fn review_threads_of(
        discussion: &perch_core::Discussion,
        item_id: &str,
        head: &str,
    ) -> Vec<CommentThread> {
        project_review_threads(discussion, item_id, head, file_comment_anchor)
    }

    #[test]
    fn a_comment_on_a_file_is_on_the_lines_its_permalink_names() {
        let body = file_comment_body(
            "https://github.com/a/b",
            "orig",
            "src/my file.rs",
            861,
            863,
            "Unsigned types are untested.",
        );
        assert_eq!(
            body,
            "https://github.com/a/b/blob/orig/src/my%20file.rs#L861-L863\n\n\
             Unsigned types are untested."
        );
        let mut root = comment(1, None, "2026-09-16T11:38:00Z");
        root.path = "src/my file.rs".into();
        root.line = None;
        root.original_line = None;
        root.body = body;
        let threads = review_threads_of(&discussion(vec![root.clone()]), "w", "fallback");
        let thread = &threads[0];
        assert_eq!(
            thread.anchor,
            Some(Anchor {
                path: "src/my file.rs".into(),
                start_line: 861,
                line: 863,
                side: Side::Right,
                commit_sha: "orig".into(),
            })
        );
        assert!(!thread.outdated, "a comment on a file stays on it");
        assert_eq!(thread.messages[0].body, "Unsigned types are untested.");

        // A link at another commit is to the base side's lines.
        root.body = file_comment_body(
            "https://github.com/a/b",
            "base",
            "src/my file.rs",
            7,
            7,
            "x",
        );
        let (anchor, body) = file_comment_anchor(&root, "fallback").unwrap();
        assert_eq!(
            (anchor.side, anchor.start_line, anchor.line),
            (Side::Left, 7, 7)
        );
        assert_eq!(anchor.commit_sha, "orig");
        assert_eq!(body, "x");

        // Anything else on a file has no lines.
        for other in [
            "Looks fine.".to_string(),
            file_comment_body(
                "https://github.com/o/other",
                "orig",
                "src/my file.rs",
                7,
                7,
                "x",
            ),
            file_comment_body("https://github.com/a/b", "orig", "src/other.rs", 7, 7, "x"),
            "https://github.com/a/b/blob/orig/src/my%20file.rs#L9-L3".to_string(),
        ] {
            root.body = other;
            assert_eq!(
                file_comment_anchor(&root, "fallback"),
                None,
                "{}",
                root.body
            );
        }
        let threads = review_threads_of(&discussion(vec![root.clone()]), "w", "fallback");
        assert_eq!(threads[0].anchor, None);
        assert!(threads[0].outdated);

        // A comment on lines is on them, whatever it opens with.
        let mut on_lines = comment(2, None, "2026-09-16T11:38:00Z");
        on_lines.body = file_comment_body("https://github.com/a/b", "orig", "a.rs", 7, 7, "x");
        assert_eq!(file_comment_anchor(&on_lines, "fallback"), None);
    }
}
