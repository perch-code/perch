use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TodoId {
    Single(u64),
    Target {
        project: u64,
        kind: ItemKind,
        iid: u64,
    },
}

fn positive(raw: &str) -> Option<u64> {
    let n: u64 = raw.parse().ok()?;
    (n != 0 && n.to_string() == raw).then_some(n)
}

impl TodoId {
    fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.strip_prefix("gl:todo:")?.split(':');
        let project = positive(parts.next()?)?;
        let Some(kind) = parts.next() else {
            return Some(Self::Single(project));
        };
        let kind = match kind {
            "mr" => ItemKind::PullRequest,
            "issue" => ItemKind::Issue,
            _ => return None,
        };
        let iid = positive(parts.next()?)?;
        parts
            .next()
            .is_none()
            .then_some(Self::Target { project, kind, iid })
    }

    fn of(todo: &GitLabTodo) -> Self {
        match (
            todo.project.as_ref().and_then(|p| p.id),
            todo.item_kind(),
            todo.target_iid(),
        ) {
            (Some(project), Some(kind), Some(iid)) if project > 0 => {
                Self::Target { project, kind, iid }
            }
            _ => Self::Single(todo.id),
        }
    }

    fn native(self) -> String {
        match self {
            Self::Single(id) => format!("gl:todo:{id}"),
            Self::Target { project, kind, iid } => {
                let kind = if kind == ItemKind::Issue {
                    "issue"
                } else {
                    "mr"
                };
                format!("gl:todo:{project}:{kind}:{iid}")
            }
        }
    }
}

/// Accept persisted single To-Do IDs and project-scoped issue/MR group IDs.
pub fn valid_notification_id(id: &str) -> bool {
    TodoId::parse(id).is_some()
}

impl GitLabForge {
    async fn pending_todos(&self, target: Option<TodoId>) -> Result<Vec<GitLabTodo>, ForgeError> {
        let mut url = format!("{}/todos?state=pending", self.api_base);
        if let Some(TodoId::Target { project, .. }) = target {
            url.push_str(&format!("&project_id={project}"));
        }
        let mut rows: Vec<GitLabTodo> = self.all_pages(&url).await?;
        if rows.iter().any(|row| row.id == 0) {
            return Err(ForgeError::Decode("GitLab returned a zero To-Do ID".into()));
        }
        if let Some(id) = target {
            let group = match id {
                TodoId::Single(id) => rows.iter().find(|row| row.id == id).map(TodoId::of),
                _ => Some(id),
            };
            rows.retain(|row| Some(TodoId::of(row)) == group);
        }
        Ok(rows)
    }

    fn todo_threads(&self, todos: Vec<GitLabTodo>) -> Result<Vec<perch_core::Thread>, ForgeError> {
        let mut groups = std::collections::BTreeMap::new();
        for todo in todos.into_iter().filter(|t| t.project.is_some()) {
            let id = TodoId::of(&todo).native();
            let number = todo.id;
            let target = todo.item_kind().zip(todo.target_iid());
            let mut thread = todo.into_thread(self.host())?;
            thread.id = id.clone();
            thread.forge = Some(self.id().clone());
            if let Some((kind, iid)) = target {
                let key = SubjectKey::new(thread.repository.key.clone(), kind, iid);
                thread.subject.url = Some(self.web_url(&WebUrlTarget::Subject(key)));
            }
            let group = groups.entry(id);
            match group {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert((thread, number));
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let (prior, n): &(perch_core::Thread, u64) = entry.get();
                    if (thread.updated_at, number) > (prior.updated_at, *n) {
                        entry.insert((thread, number));
                    }
                }
            }
        }
        let mut rows: Vec<_> = groups.into_values().map(|(row, _)| row).collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.updated_at));
        Ok(rows)
    }
}

impl NotificationForge for GitLabForge {
    /// A To-Do is pending or done; it has no read state of its own.
    fn features(&self) -> perch_forge::NotificationFeatures {
        perch_forge::NotificationFeatures {
            unread: false,
            unsubscribe: false,
        }
    }

    fn poll_notifications<'a>(
        &'a self,
        previous: Option<&'a str>,
    ) -> BoxFuture<'a, Result<NotificationPoll, ForgeError>> {
        Box::pin(self.consistent_read(move |retry| async move {
            let todos = self.pending_todos(None).await?;
            let legacy_ids: std::collections::BTreeMap<_, _> = todos
                .iter()
                .filter_map(|todo| {
                    let group = TodoId::of(todo);
                    matches!(group, TodoId::Target { .. })
                        .then(|| (TodoId::Single(todo.id).native(), group.native()))
                })
                .collect();
            let rows = self.todo_threads(todos)?;
            let snapshot = Conditional::from_snapshot(
                (&rows, &legacy_ids),
                if retry { None } else { previous },
            )?;
            let threads = match snapshot {
                Conditional::Unchanged => Conditional::Unchanged,
                Conditional::Changed { validator, .. } => Conditional::Changed {
                    value: rows,
                    validator,
                },
            };

            Ok(NotificationPoll {
                threads,
                legacy_ids,
                poll_interval_secs: None,
            })
        }))
    }

    fn fetch_notification<'a>(
        &'a self,
        id: &'a RemoteId,
    ) -> BoxFuture<'a, Result<Option<perch_core::Thread>, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let id = TodoId::parse(id.as_str())
                .ok_or_else(|| ForgeError::InvalidRequest("invalid GitLab To-Do ID".into()))?;
            Ok(self
                .todo_threads(self.pending_todos(Some(id)).await?)?
                .pop())
        }))
    }

    fn mark_read<'a>(&'a self, _id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async { Err(ForgeError::Unsupported("mark a GitLab To-Do read")) })
    }
    fn ignore<'a>(&'a self, _id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async {
            Err(ForgeError::Unsupported(
                "unsubscribe from GitLab notification threads",
            ))
        })
    }

    fn mark_done<'a>(&'a self, id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let target = TodoId::parse(id.as_str())
                .ok_or_else(|| ForgeError::InvalidRequest("invalid GitLab To-Do ID".into()))?;
            // Read every pending duplicate before mutating the collection (otherwise
            // entries shift between pages). This also reconstructs groups after restart.
            let (account, ids) = self
                .consistent_read(|_| async {
                    let ids: std::collections::BTreeSet<_> = self
                        .pending_todos(Some(target))
                        .await?
                        .into_iter()
                        .map(|t| t.id)
                        .collect();
                    Ok((self.account_version()?, ids))
                })
                .await?;
            for id in ids {
                let url = format!("{}/todos/{id}/mark_as_done", self.api_base);
                self.http
                    .send_for_credentials(Method::POST, &url, None, account)
                    .await?;
            }
            Ok(())
        })
    }
}
