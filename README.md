# undostack

Undo the one step your AI agent got wrong.

`undostack` is a local command-line tool for taking named, numbered snapshots while an AI coding agent edits your project. When an agent makes ten changes and only the seventh was wrong, you can restore the snapshot from before that step without throwing away everything else.

- Local only: no network calls, no APIs, no background daemon, no uploads, no telemetry.
- Zero third-party dependencies: one Rust source file (`src/main.rs`) built with the standard library.
- Content-addressed storage: snapshots live in `.undostack/` and identical file contents are stored once, keyed by SHA-256.
- Reversible undo: every `undo --yes` that changes files creates a safety snapshot first.

## Build

You need a Rust toolchain. There are no crates to download.

```sh
cargo build --release --offline
./target/release/undostack --help
# Windows: .\target\release\undostack.exe --help
```

Put the binary on your `PATH` so hooks and scripts can call it as `undostack`.

## Quick start

```sh
undostack snap "before cleanup"

# ... your AI agent edits files ...

undostack snap "after step 7"
undostack list
undostack diff 1
undostack undo 1 --dry-run
undostack undo 1 --yes
```

`undo 1 --yes` first saves the current working tree as a safety snapshot, then restores the tracked files to exactly what snapshot 1 contained.

## The five commands

Only these five commands exist. Every command accepts `--json`.

### `undostack snap "<label>" [--json]`

Snapshots the current directory as the next sequential snapshot (ids start at 1), with the given label and a UTC timestamp.

- Entries named `.git`, `node_modules`, `.undostack`, `dist`, and `build` are skipped at every depth (case-insensitive).
- Symbolic links and special files are skipped. Empty directories are not recorded.
- Labels must be non-empty, at most 120 characters, and contain no control characters.
- Identical file contents are stored once as SHA-256 blobs. Repeated snapshots reuse existing blobs.
- Snapshot ids are allocated from the files in `.undostack/snapshots/`, so a corrupt snapshot keeps its id reserved without blocking new snapshots. The change list is computed against the newest earlier snapshot whose metadata still loads, falling back to an empty baseline only if none loads.

### `undostack list [--json]`

Lists snapshots in id order: id, UTC time, number of files changed since the previous snapshot, and label.

- The first snapshot is compared with an empty baseline, so its changed count equals the number of tracked files it contains.
- Later snapshots count added, modified, and deleted paths relative to the previous snapshot.
- If any snapshot's metadata is corrupt, `list` exits 1 and names that snapshot. `list` reads every snapshot by design; `snap` and commands aimed at a healthy snapshot are unaffected.

### `undostack diff <id> [--json]`

Read-only. Lists the files that differ between snapshot `<id>` and the current working tree, using these statuses:

| Status | Meaning |
| --- | --- |
| `restore` | The file is in the snapshot but missing from the working tree. |
| `overwrite` | The file is in both, but the current content differs. |
| `delete` | The file exists in the working tree but is not in the snapshot. |

The command validates the snapshot metadata and blobs, prints the list, and writes nothing.

### `undostack undo <id> --dry-run [--json]`

Prints the undo plan without touching any files. Each path is marked `restore`, `overwrite`, or `delete`, and the footer says `Dry run: no files were modified.` Exits 0.

### `undostack undo <id> --yes [--json]`

Applies the undo plan:

1. Validates the target snapshot and every referenced blob.
2. If the working tree already matches the target, reports that nothing needs to change and writes nothing.
3. Otherwise, captures the current working tree as a safety snapshot labelled `auto: before undo #<id>`.
4. Deletes tracked files that are absent from the target, restores missing files, and overwrites files whose contents differ.

Any undo can itself be undone: run `undostack undo <safety-id> --yes` using the id printed in the output. If applying fails after the safety snapshot was created, the error message includes that recovery command.

### `undostack undo <id>` without flags

Running `undostack undo <id>` with neither `--dry-run` nor `--yes` only prints the plan and exits 0. It never writes files. This is the safe default.

Giving both `--dry-run` and `--yes` is an argument error (exit 2).

## `--dry-run` vs `--yes`

| Invocation | Changes project files | Creates a safety snapshot | JSON `action` | Exit on success |
| --- | --- | --- | --- | --- |
| `undo <id>` | No | No | `plan` | 0 |
| `undo <id> --dry-run` | No | No | `dry-run` | 0 |
| `undo <id> --yes` | Yes, if files differ | Yes, if files differ | `undo` | 0 |

If you are unsure what will happen, run plain `undo <id>` or `undo <id> --dry-run` and read the plan first. Only `--yes` modifies the working tree.

## Storage, backup, and cleanup

Snapshots are stored in `.undostack/` inside the directory where you run the command:

```text
.undostack/
  snapshots/
    00000001.json          # metadata: id, label, time, path/hash/size list
    00000002.json
  objects/
    2d/
      2d27fb...            # raw file bytes, named by their SHA-256 hash
  tmp/                     # short-lived staging files for atomic writes
```

- The snapshot root is always the current working directory; `undostack` does not search upward for a repository root. Run it from your project root to keep one history.
- Files are addressed by the SHA-256 of their contents. If two files or two snapshots contain the same bytes, only one blob is stored.
- `.undostack/` is never snapshotted and is never modified or deleted by `undo`.

**Backup:** copy the whole `.undostack/` directory while the project is idle. For example, `cp -a .undostack /somewhere/undostack-backup` or `tar -czf undostack-backup.tar.gz .undostack`. To move history to another copy of the project, copy `.undostack/` into that project's root.

**Cleanup:** there is no garbage-collection command; the tool intentionally stops at five commands. To erase all history, delete the entire `.undostack/` directory. Project files are unaffected. Do not delete individual snapshot files or hand-edit metadata, since that can trip the corruption checks. Add `.undostack/` to each project's `.gitignore` so snapshot data is not committed.

## Safety boundaries

- **Scope:** only the current directory is captured. Stored paths are relative and validated; absolute paths, `..`, backslashes, `:`, control characters, and excluded directory names are rejected.
- **Exclusions:** entries named `.git`, `node_modules`, `.undostack`, `dist`, and `build` are skipped at every depth and are never read, written, or deleted. Undo will not touch anything inside them.
- **Symlinks:** symbolic links and special files are ignored and never followed. Restore refuses to proceed if a symbolic link blocks a destination or parent path.
- **What is restored:** regular file bytes only. Executable bits, ownership, timestamps, and empty directories are not tracked. Undo may remove directories that become empty after its file deletions, or clear a directory whose files are all scheduled for deletion so a restored file can take its place. A snapshot aborts if the working tree contains a non-UTF-8 file name, or a name that metadata cannot store (one containing a backslash, a colon, or a control character).
- **Exact target state:** `undo --yes` removes tracked working-tree files that are absent from the target snapshot. Review the plan before applying it. The safety snapshot is your path back.
- **Corruption checks:** metadata must parse and match the schema; a listed file path may not also be the parent directory of another listed file; paths and hashes must be valid; every referenced blob must exist with the recorded size and matching SHA-256. A command that targets a corrupt snapshot or object exits 1 before writing any project file or safety snapshot. A corrupt snapshot does not block `snap` or an `undo --yes` aimed at a different snapshot: it keeps its id reserved, and the delta baseline skips it in favor of the newest earlier readable snapshot. `list` reads every snapshot, so it still exits 1 on any corrupt entry.
- **Case-insensitive filesystems:** on Windows and on case-insensitive macOS volumes, `undo --yes` refuses before writing anything (exit 1) if the target snapshot contains paths that differ only by letter case, because they would resolve to the same file or directory.
- **Failure handling:** if an I/O failure happens during apply after the safety snapshot exists, `undostack` exits 1 and prints the command to restore the safety snapshot. The working tree may be partially changed at that point.
- **Concurrency:** there is no lock file and no daemon. Do not run multiple mutating commands at the same time. A multi-file snapshot is not an atomic point-in-time image; if a source file changes while it is being stored, `snap` fails and asks you to retry.
- **Not a backup system:** `.undostack/` lives inside the project. Disk loss, deletion of the project, or deletion of `.undostack/` also loses the history. It does not replace Git or filesystem backups.

## JSON output

With `--json`, each call prints one compact JSON document to stdout. Every object has exactly these five fields, in this order:

```json
{"id":2,"label":"step-2","time":"2026-12-28T13:55:08Z","files_changed":[{"path":"notes.txt","status":"modified"}],"action":"snapshot"}
```

- `id`: positive integer snapshot id.
- `label`: snapshot label string.
- `time`: UTC timestamp in `YYYY-MM-DDTHH:MM:SSZ` form.
- `files_changed`: array of `{"path": string, "status": string}`.
- `action`: one of `snapshot`, `list`, `diff`, `plan`, `dry-run`, `undo`.

`list --json` prints an array of these objects, one per snapshot, each with `"action":"list"`.

For `snapshot` and `list`, statuses are `added`, `modified`, or `deleted` relative to the previous snapshot. For `diff`, `plan`, `dry-run`, and `undo`, statuses are `restore`, `overwrite`, or `delete`.

Errors are never JSON. They go to stderr as English text with a non-zero exit code.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success. |
| `1` | Corrupt snapshot or object, storage error, or I/O failure. Corrupt snapshots are detected before any write. |
| `2` | Invalid arguments, unknown command, missing or extra arguments, unknown snapshot id, or conflicting flags. An English error and usage text are printed to stderr. |

## Repository layout

```text
Cargo.toml        package manifest, no dependencies
Cargo.lock        lockfile for the single local package
src/main.rs       complete CLI implementation
tests/drill.py    three-step drill; writes only under tests/
README.md
LICENSE           MIT
.gitignore
```

Run the unit tests and the drill locally:

```sh
cargo test --offline
cargo build --release --offline
python tests/drill.py
```

The drill creates one sandbox directory under `tests/`, changes files only inside that sandbox, and removes it on success. Set `UNDOSTACK_DRILL_KEEP=1` to keep the sandbox for inspection.

## 中文说明

`undostack` 是一个纯本地命令行工具：AI 编程助手连续改文件时，你可以手动打快照点；事后按快照挑着回滚，而不必把整批改动全部撤掉。

### 特性

- 完全本地：运行时不联网、不调用 API、没有后台常驻进程、不上传任何内容、无遥测。
- 零第三方依赖：单个 Rust 源文件 `src/main.rs`，只用标准库。
- 内容寻址去重：快照存在当前目录的 `.undostack/`，文件内容按 SHA-256 存入 `objects/`，相同内容只存一份。
- 可逆撤销：每次真正改文件的 `undo --yes` 都会先自动打一个安全快照。

### 构建

```sh
cargo build --release --offline
./target/release/undostack --help
# Windows 下为 .\target\release\undostack.exe --help
```

把生成的可执行文件放进 `PATH`，之后即可直接用 `undostack` 调用。

### 五个命令

只实现下面五个命令，每个都支持 `--json`。

1. `undostack snap "<label>" [--json]`：把当前目录打成下一个序号快照（序号从 1 开始），记录标签和 UTC 时间。任意深度下名字为 `.git`、`node_modules`、`.undostack`、`dist`、`build` 的条目都会跳过（不区分大小写）。符号链接和特殊文件不记录，空目录不记录。标签不能为空，最多 120 个字符，不能含控制字符。相同内容只存一份 blob。快照序号按 `.undostack/snapshots/` 里已有的快照文件分配，损坏的快照会保留自己的序号，不会卡住新快照；变更统计相对更早的、元数据仍可读取的最新快照计算，都读不到时才退回空基线。
2. `undostack list [--json]`：按序号列出快照的 ID、UTC 时间、相对上一个快照变化的文件数和标签。第一个快照与空基线比较，所以变化数等于它包含的文件数；后面的快照统计相对上一个快照的新增、修改、删除路径数。只要有一个快照元数据损坏，`list` 就会退出 1 并指明该快照（它本来就要读取全部快照）；`snap` 以及针对健康快照的命令不受影响。
3. `undostack diff <id> [--json]`：只读。列出目标快照与当前工作区之间的差异：`restore` 表示快照里有但当前缺失，`overwrite` 表示两边都有但内容不同，`delete` 表示当前有但快照里没有。会先校验快照元数据和 blob，再打印清单，不写任何文件。
4. `undostack undo <id> --dry-run [--json]`：只打印撤销计划，标明每个文件会 `restore`、`overwrite` 还是 `delete`，结尾明确写着 `Dry run: no files were modified.`，退出码 0，不动任何文件。
5. `undostack undo <id> --yes [--json]`：真正还原。先校验目标快照和所有引用到的 blob；如果当前状态已经与目标一致，就只报告无需改动，不写文件也不新建安全快照；否则先把当前状态打成安全快照（标签固定为 `auto: before undo #<id>`），再删除目标快照里没有的文件、还原缺失文件、覆盖内容不同的文件。输出会打印安全快照的 ID，用 `undostack undo <安全快照ID> --yes` 即可把这次撤销再撤回来。如果写回阶段在安全快照之后发生错误，命令退出 1，错误信息里会给出恢复命令。

补充：`undostack undo <id>` 既不带 `--dry-run` 也不带 `--yes` 时，只打印计划并退出 0，绝不写文件；`--dry-run` 与 `--yes` 同时出现属于参数错误，退出 2。

### `--dry-run` 与 `--yes` 的区别

| 调用方式 | 是否改项目文件 | 是否创建安全快照 | JSON `action` | 成功退出码 |
| --- | --- | --- | --- | --- |
| `undo <id>` | 否 | 否 | `plan` | 0 |
| `undo <id> --dry-run` | 否 | 否 | `dry-run` | 0 |
| `undo <id> --yes` | 有差异时才改 | 有差异时才建 | `undo` | 0 |

拿不准时先运行不带参数的 `undo <id>` 或 `undo <id> --dry-run` 看计划；只有 `--yes` 会改工作区。

### 快照存哪、怎么备份与清理

- 存储位置：在运行命令的当前目录下创建 `.undostack/`；它不会向上寻找仓库根目录，所以请始终在项目根目录运行，保持单一历史。
- 结构：`snapshots/00000001.json` 存序号、标签、时间和路径/哈希/大小清单；`objects/<哈希前两位>/<完整 SHA-256>` 存文件原始字节；`tmp/` 只放原子写入用的临时文件，不参与快照。
- 去重：按内容哈希寻址，跨文件、跨快照复用相同内容的 blob；但每个快照仍各有一份元数据，不做自动回收。
- 备份：项目空闲时整体复制 `.undostack/`，例如 `cp -a .undostack /某处/undostack-backup` 或 `tar -czf undostack-backup.tar.gz .undostack`；换机器时把 `.undostack/` 放回项目根目录即可。
- 清理：因为只保留五个命令，没有自动垃圾回收命令。要清空全部历史，手动删除整个 `.undostack/` 目录即可，项目文件不受影响。不要只删个别快照文件或手改元数据，否则会触发损坏检查。请把 `.undostack/` 写进项目的 `.gitignore`，不要提交到 Git。

### 安全边界

- 只操作运行命令的当前目录；快照内路径全部是相对路径，并拒绝绝对路径、`..`、反斜杠、冒号、控制字符和被排除的目录名。
- 名字为 `.git`、`node_modules`、`.undostack`、`dist`、`build` 的条目在任意深度都被跳过，不读、不写、不删；撤销也不会碰它们。
- 符号链接和特殊文件不追踪、不跟随；如果目标位置或父路径被符号链接挡住，恢复会在写入前拒绝。
- 只还原普通文件的字节内容，不记录可执行位、属主、时间戳和空目录；撤销时可能清理变空的目录，或清掉文件全部在待删除列表里的目录，以便放回目标文件。工作区出现非 UTF-8 文件名，或文件名带反斜杠、冒号、控制字符等无法写入元数据的字符时，快照会直接失败。
- `undo --yes` 会把工作区还原成目标快照的精确文件集合：目标快照里没有的普通文件会被删除（包括快照之后新增的文件），所以执行前请先看计划；安全快照保证可以撤回。
- 损坏检查：元数据必须能解析且符合结构，同一路径不能既是文件又是另一个文件的父目录，路径与哈希必须合法，每个被引用的 blob 必须存在、大小正确且 SHA-256 一致。针对损坏快照或对象的命令会在写入任何项目文件或安全快照之前退出 1。损坏的快照不会阻塞 `snap`，也不会阻塞针对其它快照的 `undo --yes`：它继续占用自己的序号，计算变更时会跳过它，改用更早的、可读取的最新快照作为基线；`list` 需要读取全部快照，所以只要存在损坏条目仍会退出 1 并指出是哪一个。
- 不区分大小写的文件系统：在 Windows 以及默认不区分大小写的 macOS 卷上，如果目标快照里存在仅大小写不同的路径，`undo --yes` 会在写入任何内容之前直接拒绝（退出 1），避免它们落到同一个文件或目录上。
- 没有锁文件，也没有守护进程；不要并发运行多个会写状态的命令。多文件快照不是全局原子时点：如果打包过程中源文件又发生变化，`snap` 会失败并提示重试。
- 如果写回阶段在安全快照之后发生 I/O 失败，命令退出 1，并给出恢复安全快照的命令；此时工作区可能已被部分修改。
- 它不是完整备份系统，也不能替代 Git：`.undostack/` 就在项目里，磁盘损坏、项目被删或 `.undostack/` 被删，历史也会一起丢失。

### JSON 输出与退出码

- `--json` 每次只向 stdout 输出一个紧凑 JSON 文档。每个对象恰好五个字段：`id`、`label`、`time`、`files_changed`、`action`。`list --json` 输出由这些对象组成的数组。
- `files_changed` 是 `{"path": string, "status": string}` 数组。`snapshot` / `list` 的状态为 `added`、`modified`、`deleted`；`diff` / `plan` / `dry-run` / `undo` 的状态为 `restore`、`overwrite`、`delete`。`action` 取值为 `snapshot`、`list`、`diff`、`plan`、`dry-run`、`undo`。
- 错误不输出 JSON，只向 stderr 打印英文错误信息。
- 退出码：0 成功；1 快照或对象损坏、存储错误、I/O 错误（快照损坏会在任何写入前被发现）；2 参数错误、未知命令、参数缺失或多余、未知快照 ID、`--dry-run` 与 `--yes` 冲突，此时 stderr 会打印英文用法。

## Agent integration

Hooks can take a snapshot automatically so every agent edit gets its own numbered restore point. Paste this command into your hook:

```sh
undostack snap "agent-edit"
```

Example for a `PostToolUse` hook that runs after file edits:

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "Edit|Write|MultiEdit",
        "hooks": [
          {
            "type": "command",
            "command": "undostack snap \"agent-edit\""
          }
        ]
      }
    ]
  }
}
```

Keep the hook's working directory at your project root, since `undostack` snapshots the current directory. Each edit creates a small metadata file, while unchanged contents are deduplicated by SHA-256. Run `undostack list` to find the step you want, then `undostack undo <id> --dry-run` before `undostack undo <id> --yes`.

Pairs with lowbar
