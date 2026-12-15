![Rust](https://github.com/ul1234/gituse/workflows/Rust/badge.svg)

# gituse
A simple Git client based on keyboard shortcuts

forked from "https://github.com/vamolessa/verco" and do some refactoring

## Workspace

The main screen has three panes: the changed files of a commit (top left), the commits (bottom
left) and the diff of the file under the cursor (right). `Tab` / `Shift+Tab` move the keys from
one pane to the next. The arrows never leave the pane they are used in. The mouse works too:
click to select, wheel to scroll, drag to select text (it is copied when the button goes up),
double click a file to read its diff. When a line of the diff is longer than the pane, a bar
shows in the bottom border of the pane: click or drag it to move the code sideways.

The first row of the commit list is the uncommitted changes. It is there only while the working tree has changes, else the list starts with the newest commit.

### Commits

| Key | Action |
| --- | --- |
| `o` | switch between all commits and only mine (not on the base branch, no merges) |
| `h` / `H` | history of the file / of the line the editor was at (see "Editor") |
| `Esc` | back to all commits after `h` / `H` |
| `Ctrl+f` | filter the loaded commits |
| `m` | mark the commit as the base of a comparison, the files and diffs then show base..commit |
| `Enter` | details of the commit |
| `c` `M` `r` `R` | checkout, merge, reset to the commit, reset to HEAD |
| `f` `p` `P` `g` | fetch, pull, push, push to gerrit |
| `y` | copy the full hash |
| `B` | open the pull request of the commit in the browser (GitHub and Bitbucket Server) |
| `d` | show the commit in the editor, as its page of changes (needs about 2 seconds, Zed has to open the repository first) |

The base branch of "mine" is `origin/lte_cue_system_int` when the repository has it, else the
default branch of the remote (`origin/HEAD`), else every commit is shown.

### Files

| Key | Action |
| --- | --- |
| `Enter` | read the diff of the file |
| `Left` / `Right` | close / open a folder |
| `/` | search in the diff |
| `h` / `H` | history of the file / of its first changed line |
| `e` / `d` | open the file in the editor / show the changes in the editor as a diff |
| `y` | copy the path |

### Diff

| Key | Action |
| --- | --- |
| arrows, `j` `k`, `PageUp` `PageDown` | scroll; `Left` / `Right` move the code sideways |
| `/` then `n` / `N` | search, next / previous match; `Esc` clears the marks |
| `]` `[` | next / previous hunk |
| `}` `{` | diff of the next / previous file |
| `v` | split (the start) or unified view |
| `W` | show or hide changes of white space (hidden at the start) |
| `F` | the whole file, or only the lines around the changes |
| `z` | only the diff, as large as the screen; again to go back |
| `e` / double click | open the file at the line in the editor |
| `d` | show the changes in the editor as a diff |
| `h` / `H` | history of the file / of the line at the top of the view |
| `y` | copy `path:line` |

## Editor (Zed)

The files are opened with the `zed` command, so it has to be on the PATH.

The program can be told where the editor was: `gituse --file <absolute path> --line <n>`. The
file tree then goes to that file in every commit that changed it, and in the list of commits
`h` and `H` show the history of that file and of that line. A task for Zed (`tasks.json`), which
can be bound to a key:

```json
{
  "label": "gituse",
  "command": "path\\to\\gituse.exe",
  "args": ["--file", "${ZED_FILE:none}", "--line", "${ZED_ROW:1}"],
  "cwd": "$ZED_WORKTREE_ROOT",
  "use_new_terminal": true
}
```

A file that is not in the repository (or `none`) is ignored.

## Other screens

`w` workspace, `s` status, `l` log, `b` branches, `t` tags, `S` stash. `Left` goes back, `Ctrl+c`
quits.
