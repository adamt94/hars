# hars documentation

## Using hars

- [Get started](../README.md#get-started): the main
  README, with the one-command install.
- [Move from Home Assistant](MIGRATE.md):
  importing an existing install.
- [Supported and planned integrations](INTEGRATIONS.md): what each
  integration does today, its limits, and what is planned.
- [Installation, updates and backups](INSTALL.md)
- [Run without Docker on Linux or macOS](NATIVE.md)
- [Docker Compose and advanced settings](INSTALL-ADVANCED.md)
- [Import details and version compatibility](IMPORT.md)
- [Shadow mode](SHADOW.md): run hars beside Home Assistant, with nothing it
  decides reaching a device, and compare their decisions.
- [Security policy](../SECURITY.md): reporting a vulnerability, and what
  hars protects.

## Working on hars

- [Contributing](../CONTRIBUTING.md): setup, checks, tests, pull requests,
  review, licence.
- [Architecture](ARCHITECTURE.md): the crates and their dependency rules,
  how hars runs, the API surface, Home Assistant compatibility, and where
  new code goes.
- Guides:
  - [Add an integration](guides/add-an-integration.md)
  - [Add an entity component](guides/add-an-entity-component.md)
  - [Add a WebSocket command or REST view](guides/add-an-api-command.md)
- [Performance guide](PERF.md): budgets, rules, how to measure, what a pull
  request must show.
- [Vector generators](../scripts/vectors/README.md): making test cases from
  Home Assistant's own code.
- [AGENTS.md](../AGENTS.md): the short version, for coding agents.

## Maintaining hars

- [Roadmap](ROADMAP.md): milestones, the MVP inventory, what's next.
- [Decision records](adr/README.md): why hars is built the way it is.
- [Performance results](perf/RESULTS.md): measured numbers over time.
- [Code of conduct](../CODE_OF_CONDUCT.md).
- CI and publishing: [`ci.yml`](../.github/workflows/ci.yml) (checks, image
  smoke test, resource budgets) and
  [`publish.yml`](../.github/workflows/publish.yml) (the ghcr.io image and GitHub Releases).

### Publishing a release

[Weekly release](../.github/workflows/weekly.yml) runs Mondays at 09:17 UTC.
To release sooner or retry a failure, run it manually on `main`. Both CI and
Publish image must have passed for the same commit. It checks both architectures
of the standard image and promotes its digest without rebuilding.
A `feat:` or `feat(scope):` commit bumps the minor version. Other changes
bump the patch. An unchanged week creates no release and can repair the
`stable` tag after an interrupted promotion.

Pushes to `main` still update `latest`. For an explicit
version (including a major bump), push a new `vX.Y.Z` tag on a green main tip.
[Publish image](../.github/workflows/publish.yml) creates the versioned images
and GitHub Release. Run Weekly release on that same tip to promote it.
Never move a published version tag. If publication stops after the versioned
image is pushed, retry on the same main commit. If main has advanced and
the workflow reports that the version already points to a different build,
choose the next unused patch version. Push that Git tag on a green main tip,
wait for Publish image to finish, then run Weekly release on the same tip.

### Launch checklist

The [install command](../README.md#get-started) assumes a public repository and
a public image. Before announcing hars, in this order:

1. Make the repository public (**Settings**, **General**, **Danger Zone**,
   **Change visibility**).
2. Turn on private vulnerability reporting in the repository's security
   settings; [SECURITY.md](../SECURITY.md) and the issue form's "Security
   problem" link depend on it. Under **Settings**, **Moderation options**,
   **Reported content**, check who may send content reports;
   [CODE_OF_CONDUCT.md](../CODE_OF_CONDUCT.md) relies on them. Make sure each
   maintainer's GitHub profile shows a way to reach them, or add a project
   contact to the Code of Conduct.
3. Create the labels the templates use that GitHub doesn't make by default:
   `integration` (the integration request form adds it) and `perf`
   ([PERF.md](PERF.md) asks for it). `bug` is one of GitHub's default
   labels. An issue form's label that doesn't exist is silently left off.

   ```sh
   gh label create integration
   gh label create perf
   ```

4. Run the publish workflow: merge to `main`, or **Actions**, **Publish
   image**, **Run workflow**. Wait for both jobs to pass.
5. Make the image public. A new ghcr.io package starts private: open the
   package (**Packages** on the repository page), **Package settings**,
   **Change visibility**, **Public**.
6. Run Weekly release after CI and image publishing pass. Check both architectures:

   ```sh
   docker logout ghcr.io
   docker buildx imagetools inspect ghcr.io/adamt94/hars:stable
   docker pull ghcr.io/adamt94/hars:stable
   ```

7. Paste the README's install command, outside any clone, on Linux, macOS
   and Windows. It downloads the raw `install.sh` or `install.ps1` and pulls
   the image, so this proves both are public. Create a login at the address
   it prints. Then follow [the Compose steps](INSTALL-ADVANCED.md#docker-compose) in
   an empty folder (no Dockerfile there to fall back on).
