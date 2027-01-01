# Issue tracker: GitHub

Use `gh` for specs and tickets in [baskrel/baskrel](https://github.com/baskrel/baskrel/issues). Before creating an issue, verify `gh repo view baskrel/baskrel --json nameWithOwner` returns `baskrel/baskrel`. Always target Core explicitly, including from forks and other checkouts.

## Issue workflow

The relationship flags below were checked with GitHub CLI 2.102.0. Check `gh version`, `gh issue create -R baskrel/baskrel --help` and `gh issue edit -R baskrel/baskrel --help` before using them with another version.

- Read the full issue and discussion: `gh issue view NUMBER -R baskrel/baskrel --json number,title,body,labels,comments`.
- Find work: `gh issue list -R baskrel/baskrel --state open --label ready-for-agent`. Use the [triage labels](triage-labels.md) for filtering and updates.
- Create a spec with `gh issue create -R baskrel/baskrel --title "TITLE" --body-file -`, supplying Markdown on standard input. Reuse an existing parent when one already tracks the feature.
- Create a child with `gh issue create -R baskrel/baskrel --parent PARENT --title "TITLE" --body-file -`. Add `--blocked-by 12,34` for dependencies.
- For existing tickets, use `gh issue edit PARENT -R baskrel/baskrel --add-sub-issue CHILD` and `gh issue edit CHILD -R baskrel/baskrel --add-blocked-by BLOCKER`. Use native GitHub relationships. If unavailable, record `Part of #PARENT` and `Blocked by: #12, #34` at the top of the child body.
- List open blockers with `gh api --paginate repos/baskrel/baskrel/issues/NUMBER/dependencies/blocked_by --jq '.[] | select(.state == "open") | .number'`. Confirm the command succeeded and returned no open issues. Check each fallback reference with `gh issue view BLOCKER -R baskrel/baskrel --json state` and start only when all blockers are closed.
- Update labels with `gh issue edit NUMBER -R baskrel/baskrel --add-label "LABEL" --remove-label "OLD"`. Explain closure with `gh issue comment NUMBER -R baskrel/baskrel --body "REASON"` before `gh issue close NUMBER -R baskrel/baskrel`.

## Pull requests as a triage surface

**PRs as a request surface: no.** Triage issues only.
