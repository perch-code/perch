use super::fixture;
use perch_core::history::{HistoryStream, HistorySubject};
use perch_forge::Forge;

#[tokio::test]
#[ignore = "requires a seeded GitLab CE instance"]
async fn history_lists_and_reads_issue_and_merge_request_with_the_same_iid() {
    let (forge, mr, issue) = fixture();
    let history = forge.history().unwrap();
    let canonical = history.history_repository(&mr.repo).await.unwrap();
    let mut cursor = None;
    let mut seen = std::collections::HashSet::new();
    loop {
        let page = history
            .history_page(&mr.repo, HistoryStream::Items, None, cursor.as_deref())
            .await
            .unwrap();
        seen.extend(page.subjects);
        let Some(next) = page.next_path else { break };
        cursor = Some(next);
    }
    for (key, body) in [
        (mr, "Merge request conversation"),
        (issue, "Issue conversation"),
    ] {
        let entry = HistorySubject {
            kind: key.kind,
            number: key.number,
        };
        assert!(seen.contains(&entry));
        let (subject, discussion) = history
            .fetch_history_subject(&key.repo, &canonical, entry)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(subject.kind(), key.kind);
        assert_eq!(subject.number(), key.number);
        assert_eq!(subject.repo(), &key.repo);
        assert_eq!(discussion.body, body);
        assert!(!discussion.comments.is_empty());
    }
}
