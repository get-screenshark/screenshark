# Contributing

Thanks for helping. Bug reports, fixes and new tools for agents are all welcome.

## Before you start

- For anything bigger than a small fix, open an issue first, so we can agree on the approach.
- Run `cargo fmt`, `cargo clippy` and `cargo test` before opening a pull request. CI builds on
  macOS, Windows and Linux; changes to one system's `capture` crate can only be checked there.
- Keep the command line free of UI code: `screenshark-agent` must not depend on a windowing
  or UI toolkit.

## The contributor license agreement

ScreenShark is licensed under the [Business Source License 1.1](LICENSE), and the same code is
also used in the ScreenShark app, whose source isn't public. So that we can keep doing both,
we ask everyone who contributes to sign the [Contributor License Agreement](CLA.md) once. You
keep the copyright in your work; the agreement gives us the right to use it in ScreenShark's
products under other licenses as well.

When you open your first pull request, a bot asks you to sign by leaving a comment. Pull
requests can't be merged until the agreement is signed.

## How pull requests are merged

This repository is published from ScreenShark's main repository. When your pull request is
approved, a maintainer applies it there, and it comes back here on the next sync with you
credited as a co-author; your pull request is then closed as merged into the main repository.
