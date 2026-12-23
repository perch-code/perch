# Building from source

You need rustup (the repository pins the toolchain) and Python 3. The
desktop app builds its speech library even if you don't use dictation,
so it also needs CMake and a C++ compiler.

- On macOS, install Xcode's command-line tools. If you use Homebrew,
  install CMake with `brew install cmake`.
- On Debian or Ubuntu, install `libgtk-3-dev libfontconfig1-dev libasound2-dev
  cmake g++`.

If `transcribe-cpp-sys` can't find CMake, check that `cmake --version` works
in the same shell you use for Cargo. The `cmake` crate calls that executable.

```bash
./scripts/bundle.sh
```

This builds `Perch.app` under the cargo target directory. Copy it to
`/Applications`, or run Perch directly:

```bash
cargo run --release -p perch-app
```

If you change Perch and run it often, use the `local` profile. It skips
link-time optimization and builds incrementally, for a slightly slower app.

```bash
cargo run --profile local -p perch-app
```

For a debug build, run `cargo run -p perch-app`. Run the workspace tests
with `cargo test --workspace`.

## Engines for hosts

The app carries `perchd` for every host it can reach, inside its own
binary, and starts the one a host needs there. Building the app builds
them: Linux and macOS, on x86_64 and arm64, with the app's profile, into
`target/engines`. So the first build, and any build after a change to the
engine, builds `perchd` up to four times before the app.

- On a Mac, the two macOS ones need nothing more. The two Linux ones need
  zig and cargo-zigbuild: `brew install zig && cargo install cargo-zigbuild`.
- On Linux, the two Linux ones need zig and cargo-zigbuild too; with
  neither, this machine's own is built with `musl-gcc` (`musl-tools`) when
  that is there. The macOS ones need Apple's SDK, with `SDKROOT` naming
  it, and are left out without.
- One that can't be built here is left out with a warning, and the app
  builds `perchd` from this checkout for such a host when it connects.
- `PERCH_ENGINES=none cargo run -p perch-app` builds none: for working on
  the app alone. `cargo clippy` and rust-analyzer build none either;
  `cargo check` does, as cargo gives a build script no way to tell.
- `PERCH_ENGINES=/whole/path` takes the four
  `perchd-<linux|macos>-<x86_64|arm64>.tar.gz` there, as the release
  workflow does.

See [How an app gets its
engines](website/src/content/docs/docs/perchd.md#how-an-app-gets-its-engines).

## Local dictation

The desktop downloads the speech models only after confirmation. The
bundles contain no weights. [Handy's Parakeet GGUF model card](https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf)
lists CC BY 4.0. The [upstream Parakeet model card](https://huggingface.co/nvidia/parakeet-unified-en-0.6b)
references the NVIDIA Open Model License Agreement.

The app's tests use a stub worker and need neither a microphone nor
downloaded models. To exercise the real worker offline, install the models
in **Settings → Voice** and use a short English speech sample. The sample
must be mono 16 kHz little-endian float PCM.

```sh
PERCH_ENGINES=none cargo build -p perch-app
PERCH_BIN="$PWD/target/debug/perch" \
  PERCH_MODELS="${PERCH_HOME:-$HOME/.perch}/voice/models" \
  PERCH_SAMPLE="$PWD/sentence.pcm" \
  cargo test -p perch-voice real_worker -- --ignored
```

To diagnose the wait after Stop, look in the desktop's
`$PERCH_HOME/logs/perch.<date>.log` (by default under `~/.perch/logs`).
`Voice model loaded` reports the backend, load time and whether the model
uses the shorter Metal streaming windows. Hovering over the microphone or
focusing it can load installed models before recording starts.
`Voice transcription finished` reports how long the worker spent catching
up after capture ended (`drain_ms`) and finishing the transcript
(`finish_ms`). `stop_to_insert_ms` measures the full wait in the editor.
These timings contain no audio or transcript text.

## Documentation website

[perch.chat](https://perch.chat/) uses Astro Starlight. Edit the Markdown
and MDX pages under [docs](website/src/content/docs/docs/). The
[homepage](website/src/content/docs/index.md) uses Starlight’s splash
template and a [custom hero](website/src/components/Hero.astro).
Add new pages to the sidebar in [astro.config.mjs](website/astro.config.mjs).

With Node.js 24 or newer and npm, run

```sh
cd website
npm ci
npm run dev
```

To try search, run `npm run build` and then `npm run preview`. The build
creates the search index and serves the repository’s [install.sh](install.sh)
at `/install.sh`. GitHub Pages publishes `website/dist/` from `main`.

## README animation

The [demo generator](scripts/demo/README.md) uses the website's UI captures.
See its instructions to refresh screenshots, preview individual scenes, or
add a feature to the 90-second WebP.

## Local forge fixtures

The adapter tests below write to disposable repositories. Run the commands
from the repository root. The Bitbucket Cloud fixture is a local REST and Git
mock. The Data Center fixture runs Atlassian’s 9.4.24 server.

| Target | Start or seed | Adapter test |
| --- | --- | --- |
| [GitHub and GitHub Enterprise](dev/github/README.md) | `dev/github/fixture up` | `dev/github/fixture smoke` |
| [GitLab CE](#gitlab-ce) | Run both seed scripts below against a local GitLab CE instance. | `cargo test -p perch-forge-gitlab --test live_ce -- --ignored` |
| [Bitbucket Data Center](dev/bitbucket-dc/README.md) | `(cd dev/bitbucket-dc && ./prepare.sh && podman-compose -p perch-bitbucket-dc up -d && python3 seed.py)` | `cargo test -p perch-forge-bitbucket --test live_local dc_reads_and_writes -- --ignored` |
| [Bitbucket Cloud](dev/bitbucket-cloud/README.md) | `python3 dev/bitbucket-cloud/server.py` | `cargo test -p perch-forge-bitbucket --test live_local cloud_reads_and_writes -- --ignored` |

### GitLab CE

Use a dedicated owner who can create groups, projects and forks, a second
user for reviews, and a runner that accepts untagged jobs. Give each user an
`api`-scoped personal access token and put each token in a separate private
file. Point the scripts at your running instance, including its web base path
if it has one. For example, with a local server on port 8929, run

```sh
export GITLAB_TEST_URL=http://127.0.0.1:8929
export GITLAB_TEST_TOKEN_FILE="$HOME/.config/perch-test/gitlab-owner-token"
export GITLAB_TEST_REVIEWER=perch-reviewer
export GITLAB_TEST_REVIEWER_TOKEN_FILE="$HOME/.config/perch-test/gitlab-reviewer-token"
ce_fixture=crates/perch-forge-gitlab/tests/live_ce
python3 "$ce_fixture/seed.py"
```

Export the `GITLAB_TEST_PROJECT` value the script prints. It identifies the
private nested project containing issue #1, merge request !1, and the CI
fixtures. Next run

```sh
python3 "$ce_fixture/seed_review.py"
```

Export the printed `GITLAB_TEST_REVIEW_MR` and `GITLAB_TEST_REVIEW_ISSUE`
values. Once the parent and child pipelines for !1 have succeeded, run the
`live_ce` command in the table. The suite uses the second account for review
writes and creates disposable branches, forks and sibling projects for
lifecycle and merge tests. [GitLab CE seed scripts](crates/perch-forge-gitlab/tests/live_ce)

### Bitbucket Data Center connections and merges

The loopback fixture uses a bearer token and trusts the CA generated by
`prepare.sh`. For another installation, set `host` to its web host and
`web_base_path` to its mount, for example `/bitbucket`. Perch derives the
REST base as `https://<host>/bitbucket/rest/api/1.0`. If a reverse proxy
serves the API elsewhere, set `api_url` to the full trusted REST base.
This example connects through an access proxy and trusts a private CA.

```toml
[forge.providers.dc]
kind = "bitbucket_data_center"
host = "git.example.com"
web_base_path = "/bitbucket"
api_url = "https://api.internal.example/bitbucket/rest/api/1.0"

[forge.providers.dc.auth]
token_env = ["BITBUCKET_DC_TOKEN"]

[forge.providers.dc.access]
header_name = "cf-access-token"
header_command = ["cloudflared", "access", "token", "-app", "https://git.example.com"]

[forge.providers.dc.tls]
ca_cert = "/etc/company/forge-ca.pem"
```

Both Bitbucket adapters fetch the PR head and compare it with the reviewed
SHA immediately before a merge. A mismatch returns a conflict. Data Center
then posts the PR version and selected strategy to `/pull-requests/{id}/merge`.
On 9.x and later, the same endpoint accepts `autoMerge: true`. Bitbucket
can merge immediately or keep the PR open in its native auto-merge queue
while requirements are pending. On Cloud, an HTTP 202 represents an
immediate merge being processed asynchronously. Perch follows the merge task.
[Data Center 9.4 pull request API](https://developer.atlassian.com/server/bitbucket/rest/v904/api-group-pull-requests/)

Data Center’s repository response can include the parent of a fork in
`origin`. The field is optional. Stock 9.4 has no supported REST endpoint
for repository disk size, so the adapter reports size lookup as unsupported. [Atlassian’s repository size guidance](https://support.atlassian.com/bitbucket-data-center/kb/how-to-find-the-size-of-a-repository-hosted-on-bitbucket-datacenter/)

Data Center 9.4 applies `filterText` on a repository's pull request listing.
Its dashboard supports the author and reviewer roles, but does not apply
`filterText`. Perch searches the titles and descriptions returned by that
role query. Sorting by last activity uses server pagination. Sorting by
creation date requires reading the matching candidates for each repository
or dashboard state. Perch sorts up to 200 matching pull requests per stream.
Larger searches ask the reader to narrow the query or sort by last activity.

For a remote file edit, Perch verifies the branch head before sending the
multipart update. Data Center uses `sourceCommitId` to detect intervening
changes to an existing file. When creating a file, Data Center requires Perch
to omit `sourceCommitId`. The branch can advance after the preflight check,
and a concurrent change to a different path can also advance it during an edit.
