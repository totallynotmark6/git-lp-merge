# git-lp-merge

![GitHub License](https://img.shields.io/github/license/totallynotmark6/git-lp-merge)
![GitHub Release](https://img.shields.io/github/v/release/totallynotmark6/git-lp-merge)
![Snap Support](https://img.shields.io/badge/snaps-soon-orange?logo=snapcraft)



Merge a Launchpad Git merge proposal with the same commit-message convention as
`lpshipit`, using [lpcli as a Rust library](https://github.com/canonical/lpcli#using-lpcli-as-a-rust-library).

## Install

Install Rust with rustup, then run:

```sh
cargo install --locked --path .
```

Ensure Cargo's bin directory is on `PATH`. Git can then find `git-lp-merge` as
`git lp-merge`. The project pins the Rust toolchain required by lpcli.

## Usage

Check out the target branch, fetch the proposal's source branch, then run:

```sh
git lp-merge feature-branch
```

The command reads the source branch's Launchpad merge proposals and matches
their **Merge into** repository against all configured Launchpad remotes,
regardless of their names (`origin`, `upstream`, etc.). The target
branch must match the checked-out branch. For example:

```sh
git lp-merge contributor/feature-branch --message-only
```

For a remote-tracking source, proposals are read from that remote's source
branch. For a local branch, its upstream remote is used if configured;
otherwise all Launchpad remotes are checked for the source branch.
No remotes are added or branches switched. Nothing is fetched unless
`--update-base` is specified.

Use `--remote upstream` to restrict the target repository to a particular
remote, or `--repo '~team/project/+git/repo'` to specify it explicitly (including
when the target has no local remote). A project name selects its default Git
repository. These overrides search the specified target repository directly.

The command finds a **Needs review** or **Approved** proposal matching the
target repository and both branch names. If several match, it lists them and
requires `--proposal ID`. If your local source branch has a different name
from the Launchpad branch, provide `--source-branch NAME`. The local source
commit must match the proposal's current Launchpad branch tip; fetch it first
if it is out of date.

Use `--message-only` to print the message without merging or `--edit` to review
it in Git's editor. The actual merge uses `git merge --no-ff`; if it conflicts,
resolve the conflicts and run `git merge --continue` as usual. This command
does not push changes.

Use `--update-base` to fetch the checked-out target branch's configured
upstream and fast-forward the target before merging. It fails if no upstream
is configured or the update cannot be fast-forwarded. The base update remains
in place if the subsequent proposal merge fails. This option cannot be used
with `--message-only`.

The author is the proposal registrant; reviewers are sorted Launchpad usernames
with current, non-pending **Approve** votes. The body is the proposal's commit
message, falling back to its description. A missing approval is not treated as
an error, matching lpshipit's behavior.

Run `git lp-merge auth` to authenticate with Launchpad without installing
lpcli. This uses the same credential store as `lpcli login` and replaces any
credentials already stored there.

By default, the tool uses those credentials, or public data if none are
available. Private proposals may be omitted in public mode. Use `--public` to
skip loading credentials explicitly. A branch named `auth` can be merged
using its full ref, such as `refs/heads/auth`. See
`git lp-merge -h` for all options. Git intercepts `git lp-merge --help` to
look for a manual page; use `git-lp-merge --help` for the binary's help.

## Lazygit

Lazygit's built-in merge menu cannot be extended with custom commands. To add
a separate merge action, add the following to your Lazygit `config.yml` (merge
it into any existing `customCommands` list):

```yaml
customCommands:
  - key: 'L'
    context: 'localBranches'
    description: 'Merge Launchpad proposal'
    command: 'git lp-merge {{printf "refs/heads/%s" .SelectedLocalBranch.Name | quote}}'
    output: terminal
    after:
      checkForConflicts: true
```

Find the configuration directory with `lazygit --print-config-dir`. Check out
the target branch, fetch the source if needed, select the local source branch
in Lazygit, and press `L`. The action also appears in the `?` keybindings
menu; the built-in `M` merge menu remains unchanged. Change `L` if it conflicts
with another binding.
