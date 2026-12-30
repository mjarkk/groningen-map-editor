---
name: do-release
description: Make and publish a new release of the Groningen map editor for macOS, Linux and Windows. Use when the user asks for a release, a new version, or to ship or publish what is on main. Only when they ask, never on your own.
---

# Release

Follow the steps in [docs/release.md](../../../docs/release.md). Read it every time: it has the commands, and they change. `curl -sS http://komputer:4780/` does the same for the builder.

Being asked for a release is the permission to raise the version on `main`, push that, and publish. Publish directly: no draft, and no question in between.

## Before

- It is made on a Mac with Apple silicon that can reach `komputer`. Anywhere else: say so and stop.
- `git pull --ff-only` on `main`, with nothing uncommitted. Work that is not committed is the user's: ask, never stash or throw it away.
- `git log v<latest>..HEAD` says what is new. Nothing new: say so and stop.
- Version: what the user names, or else the next patch version after the latest release (`gh release list`).

## While building

- The builder and the Mac work at the same time: ask the builder for the pushed commit in one command, and run the tests and then the release build in another. Never two cargo builds
  at once on the Mac.
- The builder answers with status 200 also when it failed. Only a last line `DONE` counts.
- Use the full commit that was pushed for the builder, the Mac build and `--target`. When `main` moves on meanwhile, the release stays at that commit.
- Unpack what the builder made in a new folder outside the repository.

## When something fails

A failed test, a build without `DONE`, or a refusal by `release/package.sh` stops the release. Tell what failed. Never leave a system out, skip a check, or replace a package of a
published release: what was wrong is fixed in the next version.

## After

- `gh api repos/mjarkk/groningen-map-editor/releases/latest` must name the new version, with three packages and `SHA256SUMS`, and the digests that `shasum` gave.
- `HOME=$(mktemp -d) target/release/groningen-map-editor update` must say that this is the newest one.
- Tell the user: the link, what is new, and per system what was tried. `package.sh` prints `NOT TRIED` for Linux and Windows; the builder starts the one for Linux once, and never the one
  for Windows.
