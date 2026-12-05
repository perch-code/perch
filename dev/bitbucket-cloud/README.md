# Local Bitbucket Cloud fixture

From the repository root, start the mock with Python 3.9+, Git and OpenSSL 1.1.1+.

```sh
python3 dev/bitbucket-cloud/server.py
```

It serves the Cloud REST API at `https://127.0.0.1:18443/2.0` and Git at `https://127.0.0.1:18443/perch/demo.git`. PR #1 compares `feature` with `main` and starts with an inline comment and a passing build. Ctrl-C stops the server. Restarting it reuses the bare repository, SQLite database, test token and local TLS credentials in `dev/bitbucket-cloud/.state`. Use `--state /path/to/empty/directory` for a fresh fixture or `--port` to choose another loopback port.

From a second terminal in the repository root, run Perch's adapter against the fixture.

```sh
cargo test -p perch-forge-bitbucket --test live_local cloud_reads_and_writes -- --ignored
```

This checks identity, PR browsing, checks and discussion reads, then posts, edits, resolves and deletes comments. The test adds discussion history to PR #1. For a custom state directory or port, pass the matching `PERCH_CLOUD_STATE` (absolute path) or `PERCH_CLOUD_PORT` environment variable to the test.

Run `python3 dev/bitbucket-cloud/test_git.py` for a standalone transport test. It starts an isolated fixture, pushes a change to an open PR, and checks that its SHA and declined state survive a restart.

## Use the repository in Perch

Add the following to your Perch configuration, replacing `/absolute/path` with the path to this checkout.

```toml
[forge.providers.local-cloud]
kind = "bitbucket_cloud"
host = "127.0.0.1:18443"
git_protocol = "https"

[forge.providers.local-cloud.auth]
token_command = ["cat", "/absolute/path/dev/bitbucket-cloud/.state/token"]

[forge.providers.local-cloud.tls]
ca_cert = "/absolute/path/dev/bitbucket-cloud/.state/tls/ca.pem"

[[repo]]
forge = "local-cloud"
path = "perch/demo"
```

For a standalone checkout, run the following command and enter the contents of the fixture's `.state/token` file at the Git password prompt.

```sh
GIT_SSL_CAINFO="$PWD/dev/bitbucket-cloud/.state/tls/ca.pem" \
    git -c credential.helper= clone https://x-token-auth@127.0.0.1:18443/perch/demo.git
```

The API models one viewer and one repository. You can push branches, open and decline PRs, edit descriptions, set drafts, submit review verdicts and work with paginated comments and inline threads. Open PRs resolve their branch tips against the Git repository. The fixture has no web UI, fork or merge simulation.
