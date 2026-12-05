# GitHub and GitHub Enterprise fixture

This fixture runs one pinned linux/amd64 image from [fullsend-ai/github-emulator](https://github.com/fullsend-ai/github-emulator/tree/c13ae79f89e15ffdb1e25df9857281fc385dfeed). It serves a real Git repository and two API layouts over loopback HTTPS. Use Bash, Git, curl 7.82+, jq and Podman Compose or Docker Compose.

From the Perch checkout, start the service and run the adapter smoke test.

```sh
dev/github/fixture up
dev/github/fixture smoke
```

`up` seeds `admin/perch-fixture` with a change on `perch-feature` targeting `main`, checks out the repository over HTTPS, and fetches the pull request ref. Repeat the command to reuse the open pull request. The smoke test reads the viewer, pull request, review threads and conversation through Perch for both API layouts. It edits the pull request description, reads it back, and restores it.

| Interface | Address |
| --- | --- |
| Web UI (login `admin`, password `admin`) | `https://localhost:19443/ui/` |
| Git Smart HTTP | `https://localhost:19443/admin/perch-fixture.git` |
| Enterprise REST and GraphQL | `https://localhost:19443/api/v3`, `https://localhost:19443/api/graphql` |
| GitHub-style REST and GraphQL | `https://localhost:19444`, `https://localhost:19444/graphql` |

To open the repository in Perch, generate a provider configuration in a dedicated home. The provider uses the Enterprise host so web and Git URLs also point to localhost.

```sh
export PERCH_HOME="$PWD/dev/github/.local/perch-home"
mkdir -p "$PERCH_HOME"
dev/github/fixture config > "$PERCH_HOME/config.toml"
cargo run --profile local -p perch-app
```

The local CA certificate is in `dev/github/.local/ca.pem`. For a separate Git checkout, set `GIT_SSL_CAINFO="$PWD/dev/github/.local/ca.pem"` on the Git command. The fixture uses the upstream seed token `ghp_admin_default_token`.

The pinned emulator accepts Perch’s GraphQL review-thread query. Its schema omits merge headline/body fields, check-rollup contexts and the update/delete issue-comment mutations. Perch’s full merge overview, checks and comment editing/deletion therefore need another target for validation.

```sh
dev/github/fixture down
```

The named Compose volumes preserve repositories, SQLite state and the CA between runs.
