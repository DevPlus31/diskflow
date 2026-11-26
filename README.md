# DiskFlow

[![CI](https://github.com/DevPlus31/diskflow/actions/workflows/ci.yml/badge.svg)](https://github.com/DevPlus31/diskflow/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/DevPlus31/diskflow)](https://github.com/DevPlus31/diskflow/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Watch data move through your filesystem in real time.**

Most disk analyzers show you what is *stored* on disk. DiskFlow shows what is *moving* right now: which processes are reading and writing, and which folders the bytes land in. It runs in your terminal on macOS, Windows and Linux.

```
┌ who moves it ─────────── ◂ read · ▸ write · ◂ freed · • touched ─────────── where it lands ┐
│rustc          ◂  997K ▸  5.8M ●⠁⠒⠈⢀⠄⠄                        ⢀⠄⠠⠄⠔⠈⠁● ◂ 17.7M tmp/         │
│                                  ⠈⠑⢄                     ⡠⠤⠃                              │
│mds_stores     ◂  3.9M ▸     - ●⠂⠒⠐⠤⢄⡀ ⠘⢄              ⢀⠊   ⣀⠠⠤⠂⠒⠐● ▸  6.6M target/debug/│
│                                     ⠛⠂⢀⡀╭─── DISK ───╮⡀⠤⠠⡀⠊                               │
│Google Chrome  ◂  146K ▸  1.9M ●⠠⠂⠰⠄⠲⢐⣔⡠│ ◂ 11.2M/s  │⠠⢁⠌⠁⣀⣀⣀⠠⠤⠤⠤⠤⠠● ▸  531B src/ui/        │
│                                    ⠁⢈⡀│ ▸ 16.1M/s  │⠅⠭⡀⠈⣀                                 │
│git            ◂  438K ▸  9.7K ●⠄⠂⠐⠁ ⢀⠂╰────────────╯ ⠑⠤⡀ ⠉⠒⠂⠠⠄⠤● ▸  133B ./             │
└───────────────────────────────────────────────────────────────────────────────────────────┘
```

- **Who moves it:** the busiest processes and their read and write rates.
- **Where it lands:** the busiest folders under the path you watch, with bytes written and freed.
- **The flow:** particles stream along each lane, more for busier lanes: one more particle for each doubling of the byte rate. Throughput sparklines and a live change log sit below.
- **Trace mode** (`--trace`, macOS and Windows) links each process to the exact files it reads and writes.

## Install

**Homebrew** (macOS, Linux)

```sh
brew install devplus31/tap/diskflow
```

**winget** (Windows)

```powershell
winget install MustaphaBenchouk.DiskFlow
```

**Prebuilt binaries:** download an archive for your platform from the [latest release](https://github.com/DevPlus31/diskflow/releases/latest), extract it, and put `diskflow` (or `diskflow.exe`) on your `PATH`. `SHA256SUMS` lists every archive's checksum.

| Platform | Archive |
| --- | --- |
| macOS, Apple silicon | `diskflow-<version>-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `diskflow-<version>-x86_64-apple-darwin.tar.gz` |
| Windows, x64 | `diskflow-<version>-x86_64-pc-windows-msvc.zip` |
| Windows, ARM64 | `diskflow-<version>-aarch64-pc-windows-msvc.zip` |
| Linux, x64 (static) | `diskflow-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM64 (static) | `diskflow-<version>-aarch64-unknown-linux-musl.tar.gz` |

**From source** (Rust 1.88 or newer):

```sh
cargo install --locked --git https://github.com/DevPlus31/diskflow
```

## Usage

```sh
diskflow                    # watch the current folder
diskflow ~/Projects         # watch a folder
diskflow ~ --depth 1        # group changes by top-level folder
diskflow . --interval 250   # sample process I/O every 250 ms
```

| Option | Meaning |
| --- | --- |
| `[PATH]` | Folder to watch for file changes (default `.`) |
| `-d`, `--depth <N>` | Folder levels below `PATH` to group by, 1 to 8 (default 2) |
| `-i`, `--interval <MS>` | Process I/O sampling interval, 100 to 10000 ms (default 500) |
| `-t`, `--trace` | Trace every file read and write (see below) |

| Key | Action |
| --- | --- |
| `p` / `space` | Pause (freezes the view; data arriving meanwhile is dropped) |
| `+` / `-` | Group by one folder level deeper or shallower |
| `q` / `Esc` / `Ctrl-C` | Quit |

### Trace mode

```sh
sudo diskflow --trace ~/Projects             # macOS
```

```powershell
diskflow --trace $HOME\Projects              # Windows, in an Administrator terminal
```

Trace mode sees every file open, read, write and close on the system. It tracks which file each open handle refers to, so every read or write is credited to an exact process and file. The lanes become real links: a dot leaves `rustc`, passes through the middle node and lands in `target/debug/`.

- **macOS** uses `fs_usage`.
- **Windows** uses Event Tracing for Windows, through the `Microsoft-Windows-Kernel-File` provider.

In trace mode the numbers count **file I/O as programs request it**, including reads served from memory. So the middle node reads **FILESYSTEM**, and the right side shows reads too. The header shows how many trace records were read and used. If none are recognised, it turns red.

Running `sudo diskflow` without `--trace` also helps: it adds other users' and system processes to the left side.

## Platform support

| | macOS | Windows | Linux |
| --- | --- | --- | --- |
| Live view (processes, folders, change log) | ✓ | ✓ | ✓ |
| Trace mode (process → file links) | ✓ `sudo` | ✓ Administrator | — |
| Per-process counters measure | physical disk I/O | all I/O, including network (middle node reads **I/O**) | physical disk I/O |

## How it works

| Side | Source | What it measures |
| --- | --- | --- |
| Left: **who moves it** | Per-process I/O counters via [`sysinfo`](https://crates.io/crates/sysinfo) | Bytes each process read and wrote |
| Right: **where it lands** | OS file watcher via [`notify`](https://crates.io/crates/notify) (FSEvents, ReadDirectoryChangesW, inotify) | Each changed file's size, compared with its last known size: bytes landing in or freed from each folder |
| Links (trace mode) | `fs_usage` on macOS, ETW on Windows | Reads and writes attributed to a process and a file through its open handle |

Outside trace mode, the operating system doesn't say which process wrote which file. So both sides meet at the middle node, and DiskFlow doesn't invent a direct link between them.

```
src/
├── sources/      background inputs → Signal channel
│   ├── processes.rs   per-process I/O sampler thread
│   ├── files.rs       file watcher + size-delta cache
│   └── trace/         kernel tracing: shared session, macOS fs_usage, Windows ETW
├── flow/         FlowModel: smoothed rates per process, folder and link; history; change log
├── lanes.rs      which particle lanes exist and how fast they emit
├── particles.rs  particle simulation (no layout knowledge)
├── rate.rs       time-aware moving average
├── app.rs        state and keys
└── ui/           ratatui rendering: flow canvas and labels, header, panels
```

## Limits

- **Other users' processes:** without `sudo` (or Administrator), you only see your own processes.
- **Page cache (macOS, Linux):** process counters count physical disk I/O. Reads served from memory don't show up, and buffered writes appear when the kernel flushes them.
- **Reads don't show on the right outside trace mode:** file watchers report changes, not reads.
- **First write to an existing file:** its earlier size is unknown, so that change shows ±0 and sets the baseline. Later writes show real deltas. Overwrites that keep the size show as *touched* (•).
- **Renames and moves write no bytes,** so they show as events. A rename over an existing file counts that file's old size as freed, so an editor's atomic save reads as the new bytes written plus the old bytes freed.
- **Very fast changes:** the file watcher batches changes made within a fraction of a second, so deltas inside one batch are approximate.
- **File storms:** past 65,536 waiting changes, extras are skipped and the header says how many.
- **Changing the grouping depth** restarts folder and link rates from zero.

Trace mode only:

- **Same-named processes are merged** on macOS, because `fs_usage` reports names, not process IDs.
- **Files opened before tracing started** can't always be named. Their bytes count for the process only.
- **Memory-mapped I/O** isn't a read or write call, so it isn't counted.
- **macOS:** `fs_usage` buffers its output, so a quiet system can lag a second or two. Very long paths can arrive truncated and count for the process only.
- **Windows:** one traced DiskFlow at a time, because the trace session is named `DiskFlow`. Network shares have no drive letter, so their traffic counts for the process only.

## Contributing

Issues and pull requests are welcome. Before opening a pull request:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs those on Windows, macOS and Linux. `tests/file_watch.rs` exercises the real OS file watcher. `tests/render.rs` draws the whole UI into an in-memory terminal.

Releases are automated: pushing a `v*` tag builds every platform, publishes the GitHub release, and updates Homebrew and winget. See [`packaging/README.md`](packaging/README.md).

## License

[MIT](LICENSE) © 2026 Mustapha Benchouk
