//! Data Center repository files and web previews.
use super::*;
use perch_forge::preview::{
    excerpt, slice_lines, Preview, Target, EXCERPT_CHARS, PREVIEW_CODE_LINES,
};
use serde_json::Value;

impl BitbucketForge {
    async fn dc_file_bytes(
        &self,
        repo: &RepoKey,
        git_ref: &str,
        path: &str,
    ) -> Result<Vec<u8>, ForgeError> {
        let encoded = Self::validate_file_path(path)?;
        let mut url = url::Url::parse(&format!("{}/raw/{encoded}", self.dc_repo_url(repo)?))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        url.query_pairs_mut().append_pair("at", git_ref);
        let response = self
            .http
            .send(Method::GET, url.as_str(), None, &[("Accept", "*/*")])
            .await?;
        Ok(response.body.to_vec())
    }

    pub(super) async fn dc_read_file(
        &self,
        repo: &RepoKey,
        git_ref: &str,
        path: &str,
    ) -> Result<Option<String>, ForgeError> {
        match self.dc_file_bytes(repo, git_ref, path).await {
            Ok(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| ForgeError::Decode("Bitbucket file is binary".into())),
            Err(ForgeError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(super) async fn dc_commit_file(
        &self,
        repo: &RepoKey,
        branch: &str,
        expected: &str,
        path: &str,
        contents: &str,
        message: &str,
    ) -> Result<String, ForgeError> {
        ChangeRefSpec::sha_only(expected).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let repo_url = self.dc_repo_url(repo)?;
        let mut branch_url = url::Url::parse(&format!("{repo_url}/commits"))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        branch_url
            .query_pairs_mut()
            .append_pair("until", &format!("refs/heads/{branch}"))
            .append_pair("limit", "1");
        self.http.resolve_credentials().await?;
        let revision = self.credential_version().ok_or_else(|| {
            ForgeError::Conflict("Bitbucket credentials changed before file edit".into())
        })?;
        let encoded = Self::validate_file_path(path)?;
        let mut metadata = url::Url::parse(&format!("{repo_url}/browse/{encoded}"))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        metadata
            .query_pairs_mut()
            .append_pair("at", expected)
            .append_pair("type", "true");
        let exists = match self.http.get_json::<Value>(metadata.as_str()).await {
            Ok(value) if value["type"] == "FILE" => true,
            Ok(_) => return Err(ForgeError::InvalidRequest("expected a file".into())),
            Err(perch_forge::HttpError::NotFound(_)) => false,
            Err(e) => return Err(e.into()),
        };
        let head: Value = self.http.get_json(branch_url.as_str()).await?;
        if !head
            .pointer("/values/0/id")
            .and_then(Value::as_str)
            .is_some_and(|current| current.eq_ignore_ascii_case(expected))
        {
            return Err(ForgeError::Conflict(
                "branch head changed before file edit".into(),
            ));
        }
        let mut fields = vec![
            ("branch", branch),
            ("message", message),
            ("content", contents),
        ];
        if exists {
            fields.push(("sourceCommitId", expected));
        }
        let (content_type, body) = Self::multipart_fields(&fields)?;
        let url = format!("{repo_url}/browse/{encoded}");
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_str(&content_type)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?,
        );
        let response = self
            .http
            .send_with_headers_for_credentials(Method::PUT, &url, Some(&body), &headers, revision)
            .await?;
        let commit: Value = serde_json::from_slice(&response.body)
            .map_err(|e| ForgeError::Decode(e.to_string()))?;
        commit["id"]
            .as_str()
            .filter(|id| ChangeRefSpec::sha_only(*id).is_ok())
            .map(str::to_owned)
            .ok_or_else(|| ForgeError::Decode("Bitbucket file edit returned no commit ID".into()))
    }

    pub(super) async fn dc_repository_size_kb(&self, repo: &RepoKey) -> Result<u64, ForgeError> {
        self.repo_parts(repo)?;
        Err(ForgeError::Unsupported(
            "repository disk size is unavailable through the Data Center REST API",
        ))
    }

    pub(super) async fn dc_preview(&self, target: &Target) -> Result<Option<Preview>, ForgeError> {
        let result = async {
            Ok::<Option<Preview>, ForgeError>(Some(match target {
                Target::Repository { repo } => {
                    let value: Value = self.http.get_json(&self.dc_repo_url(repo)?).await?;
                    Preview::Repository {
                        repo: repo.to_string(),
                        description: value["description"].as_str().unwrap_or_default().into(),
                        language: None,
                        stars: 0,
                        is_private: value["public"] != true,
                        is_archived: value["archived"] == true,
                    }
                }
                Target::Commit { repo, sha } => {
                    if sha.len() < 7 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Ok(None);
                    }
                    let value: Value = self
                        .http
                        .get_json(&format!("{}/commits/{sha}", self.dc_repo_url(repo)?))
                        .await?;
                    let full = value["id"]
                        .as_str()
                        .ok_or_else(|| ForgeError::Decode("commit has no ID".into()))?;
                    let author = &value["author"];
                    let login = author["slug"].as_str().unwrap_or_default();
                    let (subject, body) = value["message"]
                        .as_str()
                        .unwrap_or_default()
                        .split_once('\n')
                        .unwrap_or((value["message"].as_str().unwrap_or_default(), ""));
                    Preview::Commit {
                        repo: repo.to_string(),
                        sha: full.into(),
                        short_sha: full.chars().take(8).collect(),
                        subject: subject.into(),
                        body_excerpt: excerpt(body, EXCERPT_CHARS),
                        author_login: login.into(),
                        author_name: author["name"].as_str().unwrap_or_default().into(),
                        author_avatar_url: if login.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "{}/avatar.png",
                                self.web_url(&WebUrlTarget::User(login.into()))
                            )
                        },
                        committed_at: value["committerTimestamp"]
                            .as_i64()
                            .and_then(|t| Timestamp::from_millisecond(t).ok()),
                        additions: None,
                        deletions: None,
                        changed_files: None,
                    }
                }
                Target::Blob {
                    repo,
                    rev,
                    path,
                    line,
                    end_line,
                } => {
                    let bytes = self.dc_file_bytes(repo, rev, path).await?;
                    let text = std::str::from_utf8(&bytes)
                        .ok()
                        .filter(|s| !s.contains('\0'));
                    let (start_line, focus_start, focus_end, lines, total_lines) = slice_lines(
                        text.unwrap_or_default(),
                        *line,
                        *end_line,
                        PREVIEW_CODE_LINES,
                    );
                    Preview::Blob {
                        truncated: false,
                        repo: repo.to_string(),
                        rev: rev.clone(),
                        path: path.clone(),
                        start_line,
                        focus_start,
                        focus_end,
                        lines,
                        total_lines,
                        binary: text.is_none(),
                    }
                }
                _ => return Ok(None),
            }))
        }
        .await;
        match result {
            Err(ForgeError::NotFound(_)) => Ok(None),
            other => other,
        }
    }
}
