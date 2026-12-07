# Bitbucket Data Center

Run Atlassian's Bitbucket 9.4.24 container with its embedded H2 database. It serves the web UI, REST API and Git over HTTPS on loopback port 7990. Code search is disabled. The first run pulls the image and generates a CA and credentials for this checkout.

From the repository root, with Bash, OpenSSL, Python 3, Git and Podman Compose installed, run

```sh
cd dev/bitbucket-dc
./prepare.sh
podman-compose -p perch-bitbucket-dc up -d
python3 seed.py
```

With Docker, substitute `docker compose` for `podman-compose`. The seed waits for startup, creates the private repository `PERCH/demo`, pushes `main` and `perch-feature`, opens PR #1 and posts a successful build status. Rerunning the seed preserves existing branches and the PR.

Open [the pull request](https://127.0.0.1:7990/projects/PERCH/repos/demo/pull-requests/1) and sign in as `perch` using the password in `.state/password`. The browser can trust this instance using `.state/ca.pem`. The Git URL is `https://127.0.0.1:7990/scm/PERCH/demo.git`.

## Perch

Add the following to your Perch configuration. Replace both occurrences of `/absolute/path` with the absolute path to this checkout.

```toml
[forge.providers.local-dc]
kind = "bitbucket_data_center"
host = "127.0.0.1:7990"
git_protocol = "https"

[forge.providers.local-dc.auth]
token_command = ["cat", "/absolute/path/dev/bitbucket-dc/.state/token"]

[forge.providers.local-dc.tls]
ca_cert = "/absolute/path/dev/bitbucket-dc/.state/ca.pem"

[[repo]]
forge = "local-dc"
path = "PERCH/demo"
```

Run the adapter conformance test from the repository root. Each run creates scratch branches, a fork with a minimum-approval merge check, and pull requests for testing writes. The seed provisions a second account to review those pull requests.

```sh
cargo test -p perch-forge-bitbucket --test live_local dc_reads_and_writes -- --ignored
```

## Lifetime and storage

The included public 10-user test license expires after three hours. For another disposable test session after expiry, follow the fresh-instance steps below. To provide your own license for first boot, set `BITBUCKET_LICENSE_FILE` to its path before running `prepare.sh`. [Atlassian test licenses](https://developer.atlassian.com/platform/marketplace/timebomb-licenses-for-testing-server-apps/) · [Automated Bitbucket setup](https://confluence.atlassian.com/bitbucketserver/automated-setup-for-bitbucket-776640098.html)

From `dev/bitbucket-dc`, run `podman-compose -p perch-bitbucket-dc down` to stop the service and retain data. For a fresh instance, `podman-compose -p perch-bitbucket-dc down -v` removes its data volume. Delete the generated `.state` directory alongside it to regenerate credentials and TLS, then repeat startup and seeding. The TLS and admin credentials in `.state` belong to this volume.
