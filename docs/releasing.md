# Releasing

One version number covers everything that is published: the Rust workspace, the Python
package `agenz` on PyPI and the Node package `agenz` on npm.
`scripts/set_version.py` sets it everywhere and checks it.

| Package | Registry | Contents |
|---|---|---|
| `agenz` | PyPI | `abi3` wheels for CPython 3.10+: Linux manylinux_2_28 x86_64 and aarch64, macOS arm64 and x86_64, Windows x64; and the source distribution |
| `agenz` | npm | The TypeScript API and the loader |
| `agenz-<platform>` | npm | One prebuilt addon each: `darwin-arm64`, `darwin-x64`, `linux-x64-gnu`, `linux-arm64-gnu` (glibc 2.28+, as for Node.js itself); no Windows build. npm installs only the one that matches |

The Rust crates and the `agenz` CLI are not published to crates.io yet; install them
from git (`cargo install agenz-cli --git https://github.com/vutran1710/agenz`).

Three workflows do the work:

| Workflow | Runs on | Does |
|---|---|---|
| `release-pypi.yml` | a published GitHub release, or by hand | Builds and tests every wheel and the sdist, checks them with `twine`, uploads them |
| `release-npm.yml` | a published GitHub release, or by hand | Builds and tests every addon, assembles and packs the packages, installs the tarballs into an empty project to test them, publishes them |
| `pages.yml` | pushes to `main` that touch the site or docs, or by hand | Builds the website from `site/` and the repository's markdown, and deploys it to GitHub Pages |

Run by hand, the two release workflows have a `publish` checkbox that is off by default: they
build and test everything and upload nothing.

## One-time setup

### npm

1. On npmjs.com, sign in to the account that will own the packages. `agenz` and its
   platform packages (`agenz-darwin-arm64`, `agenz-linux-x64-gnu`, …) are unscoped, so
   no organization is needed.
2. Create a granular access token with read and write access to all packages (the
   platform packages do not exist before the first release, so the token cannot be
   limited to them yet; narrow it to `agenz` and `agenz-*` afterwards). It must be able
   to publish without an interactive two-factor prompt.
3. In the GitHub repository, open Settings, then Secrets and variables, then Actions, and
   add a repository secret named `NPM_TOKEN` holding the token.
4. Optional: under Settings, then Environments, create an environment named `npm` and add
   required reviewers, so that a person approves every publish. Without it, GitHub creates
   the environment on first use with no protection.

Once the packages exist you can switch to npm trusted publishing instead of a token. For
each package, on npmjs.com, add a trusted publisher: GitHub Actions, repository
`vutran1710/agenz`, workflow `release-npm.yml`, environment `npm`. Then delete the
secret. The publish job already uses npm 11 and has the `id-token` permission it needs.

### PyPI

Use one of these:

- **Trusted publishing (no secret).** On pypi.org, open Your account, then Publishing,
  and add a pending publisher: project `agenz`, owner `vutran1710`, repository
  `agenz`, workflow `release-pypi.yml`, environment `pypi`.
- **An API token.** On pypi.org, create an API token (account-wide for the first upload,
  then one scoped to the `agenz` project) and add it as the repository secret
  `PYPI_API_TOKEN`. When that secret is set, the workflow uses it; when it is not, it uses
  trusted publishing.

Optional: create an environment named `pypi` with required reviewers.

### GitHub Pages

Open Settings, then Pages, and under Build and deployment set Source to GitHub Actions.
Then run the `pages` workflow by hand (or push a change to the docs). Until Pages is
enabled, the workflow builds the site and skips the deploy. The site is published at
<https://vutran1710.github.io/agenz/>.

The landing page's demo plays back the events of a real run of
`examples/web/agents/refund-desk.agent.yaml`, recorded into `site/assets/demo-run.js`
by `site/record_demo.py`. CI records the run again and fails if the events differ, for
example after a change to the event format; rerun the script and commit the result.

## Dry run

Before the first release, and whenever the packaging changes, open Actions, pick
`release-npm`, choose Run workflow and leave `publish` unchecked; do the same for
`release-pypi`. Both build every platform and test what they built: the full test suites
on Linux and macOS arm64, a smoke test of the installed package everywhere except the
cross-built macOS x86_64 targets.

## Live check

The ready-made steps' prompts are fixed inside Agenz, so a release checks them against a
real model. CI does not run `live/`, since it would need a key and costs money. Run it by
hand with an OpenRouter key in your shell, and check every case passes:

```sh
OPENROUTER_API_KEY=… agenz test live/
```

A live test reads the process environment (its own `env:` wins); a mocked test sees only
its `env:`. Models vary from run to run: a case that fails once, rerun it before changing
a prompt, and change a prompt only with its pinned hash in `crates/agenz-model/tests/ready.rs`.

## Release

1. Set the version and commit it:

   ```sh
   python3 scripts/set_version.py 0.2.0
   git commit -am "Release v0.2.0"
   ```

2. Move the changes listed under "Unreleased" in `CHANGELOG.md` to a section for the
   new version.
3. Push and wait for CI to pass on `main`.
4. Publish a GitHub release whose tag is the version with a `v`:

   ```sh
   gh release create v0.2.0 --title v0.2.0 --generate-notes
   ```

   Publishing it starts `release-pypi` and `release-npm`. Each first checks that the tag
   matches every version in the repository, and stops if one differs.

A version with a prerelease part, such as `0.2.0-rc.1`, is published to npm under the
`next` dist-tag instead of `latest`, and to PyPI as `0.2.0rc1`, which pip installs only
when asked for prereleases.

Both workflows skip any package version that is already published, so a release that
failed halfway can be run again from the Actions tab.
