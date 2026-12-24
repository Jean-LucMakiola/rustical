# This fork

[RustiCal](https://github.com/lennart-k/rustical) with sharing between users, as it runs for
Hortula. The aim is to have none of this left once upstream has it.

| Branch | What it is |
|---|---|
| `main` | Upstream, unchanged |
| `feat/sharing` | Sharing, based on [#287](https://github.com/lennart-k/rustical/pull/287) by Thomas Steinbach, and the fixes it needs. Meant for upstream, so nothing specific to Hortula belongs here |
| `fix/*` | Single fixes offered upstream |
| `hortula` | What runs: `feat/sharing`, this file and the image build |

How sharing works: [for users and administrators](docs/setup/sharing.md),
[for developers](docs/developers/sharing.md).

## Image

Every push to `hortula` that changes more than documentation runs all tests and then builds
`ghcr.io/jean-lucmakiola/rustical:<upstream version>-hortula.<run>` for `linux/amd64`
([workflow](.github/workflows/hortula-image.yml)). There is no `latest`. The summary of the run
names the tag with its digest: deploy exactly that.

**Before the first start, copy the database.** The migrations of this fork cannot be undone, and an
official RustiCal image refuses to start afterwards.

## Source

RustiCal is licensed under the AGPL-3.0-or-later, and so is this fork. The footer of every page
links to the commit the image was built from. For that link to keep working, `hortula` is never
force-pushed.

## Changes

1. Work on `feat/sharing` (or a `fix/*` branch), with tests. A migration that has been in an image is never
   edited: add a new one.
2. Merge it into `hortula` and push.

## A new upstream release

1. Merge the release tag into `feat/sharing`. Read upstream's new migrations first: do they
   touch the tables listed in [the developer page](docs/developers/sharing.md#tables), or bring
   sharing of their own?
2. If both sides changed queries, rebuild the files in `.sqlx`.
3. Look at every new route that reads or writes calendar objects or contacts. It has to go through
   `rustical_store::shared`, or it shows private items to everyone. The compiler does not notice.
4. Run the tests, merge into `hortula`, push.
5. Start the image with a copy of a real database before it replaces the running one.

Security releases go first: merge, test, deploy, whatever else is in progress.
