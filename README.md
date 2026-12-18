# Diskette

[![CI](https://github.com/sepehr-dh99/diskette/actions/workflows/ci.yml/badge.svg)](https://github.com/sepehr-dh99/diskette/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sepehr-dh99/diskette)](https://github.com/sepehr-dh99/diskette/releases/latest)

A small, fast, retro-looking macOS app that shows what is really filling your disk.

**Download:** grab the zip from the [latest release](https://github.com/sepehr-dh99/diskette/releases/latest),
move `Diskette.app` to Applications, right-click it and choose **Open** the first time (the build
isn't notarized yet), then grant Full Disk Access when it asks.

macOS Storage settings shows "Docker 2 GB" while Docker's VM disk holds 10 GB of
images and volumes. Diskette counts every allocated byte once, assigns it to the
app or tool that owns it, and looks inside opaque blobs like `Docker.raw`.

- **Accurate**: allocated bytes (not logical), hard links counted once, APFS
  clones charged their private bytes, sparse VM disks shown at their real size,
  iCloud placeholders at 0 bytes, and a reconciliation line that adds up to what
  the disk reports.
- **Fast**: a parallel scanner built on `getattrlistbulk(2)`, folding small files
  into their folders so a multi-million-file disk fits in a few hundred MB.
- **Explains**: owners for Docker, Xcode, simulators, npm/pnpm/Yarn, Cargo, Go,
  Homebrew, Ollama, app caches, project build folders and more, plus live
  probes of Docker, `simctl` and Time Machine snapshots.
- **Safe**: removals go to the Trash (Finder's Put Back works) or through each
  tool's own cleanup command, behind a deny list that protects macOS and your
  main folders. Every action is logged to `~/Library/Logs/Diskette/actions.log`.

## Build

Requirements: macOS 13+, Xcode Command Line Tools, and rustup. The pinned Rust
version in `rust-toolchain.toml` installs itself on the first build.

```sh
./scripts/build-app.sh        # builds dist/Diskette.app and a zip
open dist/Diskette.app
```

The app uses GPUI with `runtime_shaders`, so full Xcode is not required.
For the most complete results, grant Diskette **Full Disk Access** in
System Settings > Privacy & Security; without it, protected folders are
listed as locked.

### Command line

```sh
cargo run --release -p diskette-cli -- scan            # whole Data volume
cargo run --release -p diskette-cli -- scan ~ --probes # home folder, owners, Docker, suggestions
cargo run --release -p diskette-cli -- total PATH      # alloc shared logical locked
```

### Checks

```sh
cargo test --workspace --exclude diskette-app
./scripts/fixtures/check.sh   # fixture trees vs known answers (sparse, hard links, clones, locks)
```

## Releasing

Bump `version` in `Cargo.toml` and add notes in `docs/releases/vX.Y.Z.md`, then either push a
matching tag:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

or open **Actions > Release > Run workflow** on GitHub, which tags the commit itself.

The Release workflow tests, builds and checks the app on macOS, then publishes the zip and its
SHA-256 checksum. CI runs the same checks on every push to `main`.

## Layout

| Crate | What it does |
| --- | --- |
| `crates/core` | Scanner, arena tree, accounting, volume reconciliation, treemap layout. No dependencies. |
| `crates/owners` | Owner rules, attribution, Docker/simctl/tmutil probes, cleanup suggestions. |
| `crates/actions` | The delete service: deny list, Trash, tool commands, action log. |
| `crates/platform` | macOS glue: NSFileManager Trash, Full Disk Access check. |
| `crates/cli` | `diskette` command-line tool. |
| `crates/app` | The GPUI app: Overview, Owners, Explorer, Cleanup. |

## Keys

| Keys | Action |
| --- | --- |
| Cmd-1 … Cmd-4 | Overview, Owners, Explorer, Cleanup |
| Cmd-R / Cmd-. | Rescan / stop |
| Cmd-T | Switch Platinum / Phosphor theme |
| Backspace, Cmd-Up | Enclosing folder (Explorer) |
| Double-click a row, click a block | Open a folder (Explorer) |
| Cmd-Backspace | Move selection to Trash (with confirmation) |
| Cmd-Shift-R | Reveal selection in Finder |
| Esc | Close sheet |

## Credits

Pixel font: [Departure Mono](https://departuremono.com) by Helena Zhang, SIL Open Font License 1.1
(`crates/app/assets/DepartureMono-LICENSE.txt`).

## License

MIT
