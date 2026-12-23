# Plan: packages with one program

The Windows installer, the macOS app, the `.deb`, the archives, and a new `.rpm` hold one program and the web app instead of
Node, `launcher.js` and `app/`. Goal: a smaller package with fewer parts that starts the same way and keeps its settings and
data. Not a goal: another look of the Windows or macOS app, other folders for data, an app store.

**Step one** is the program's side: `rust/src/launch.rs` (the launcher's work) and the time zone of a Windows PC
(`rust/crates/base/src/local_time/windows.rs`). Without its options the program starts as it does in the Docker image.
**Step two**, below, changes the packages. It is done in one release, after the Docker image without Node has proved itself.

**Condition for step two:** the program itself serves HTTPS with `TLS_CERT_PATH` and `TLS_KEY_PATH`, and follows an outbound
proxy and own certificates (`HTTPS_PROXY`, `NODE_EXTRA_CA_CERTS`), so that an install with them starts after the update.

## What a package holds

| Now | Then |
|---|---|
| `node/` (Node.js), `launcher.js` | – |
| `app/dist/server.js`, `app/node_modules/`, `app/package.json` | `portalcast` (`portalcast.exe`) |
| `app/public/` | `public/`, beside the program |
| `README.txt` | the same, other start commands |
| Windows: `PortalCast Server.exe` (the window) | the same |

ffmpeg stays a program of its own, found on the PATH.

## The program's options

| Option | What for |
|---|---|
| `--config <file>`, `--data <folder>` | as the launcher's |
| `--init-config` | makes both, prints where, ends |
| `--log-file <file>` | a copy of the log with local times; at 10 MB it becomes `<file>.1` |
| `--stop-on-stdin-end` | the Windows app stops the server this way |
| `--keep` | starts the server again after it ended by itself: after 1 s, 2 s, 4 s, up to 60 s |
| `--version`, `--help` | |

Who wins is exactly as with `launcher.js` (the table is in `launch.rs`): the settings file over the environment, and a database
the file names with `SQLITE_DB_PATH` over the one in `--data`. The log says when that is so.

A zone name in `TZ` needs zone files, which Windows has not; there the PC's own zone is used, and a line in the log says so.

## Step two, file by file

### Built once: `packaging/build-bundle.mjs`, `runtime-modules.mjs`, `launcher.js`

- `build-bundle.mjs` becomes a short script: takes the program (`--program <file>`) and copies it with `public/`, writes
  `README.txt`. Start by hand: `./portalcast --keep`, on Windows `portalcast.exe --keep`.
- `launcher.js` goes. `runtime-modules.mjs` goes when the Dockerfile no longer uses it.

### Linux: `packaging/linux/`

| File | Change |
|---|---|
| `portalcast.service` | `WorkingDirectory=/opt/portalcast`; `ExecStart=/opt/portalcast/portalcast` with the same `--config` and `--data`. No `--keep`: systemd restarts it, and its signals reach the server itself. `Restart=on-failure` and the protection stay: nothing is written beside the program |
| `postinstall.sh` | the same `--init-config` with the program, no longer through Node |
| `preremove.sh` | stops the service only when the package is removed (`remove` or `0`) or, for `.deb`, upgraded: an `.rpm` runs the old package's script after the new one's, and would stop the server just started |
| `postremove.sh`, `portalcast` (the command) | no change. It is `/usr/bin/portalcast`, the program `/opt/portalcast/portalcast` |
| `nfpm.yaml` | an `.rpm` from the same file: `packager: rpm` with the unit in `/usr/lib/systemd/system`; the `.deb` keeps it in `/lib/systemd/system`, since a file that moves between the two names of one folder can get lost in an update. ffmpeg is "recommended" in both |

The program is the static one of the Docker image, so it runs on every distribution of its processor. The glibc of the
build machine no longer matters.

### Windows: `packaging/windows/`

`PortalCastServer.cs`

- `Paths.Node` and `Paths.Launcher` become `Paths.Program` (`portalcast.exe`); the message about a missing file names it.
- Arguments: `--keep --log-file "<log>" --stop-on-stdin-end`. The job object and the 10 s it waits stay; the program itself
  needs at most 9.
- `Service.Stop` ends processes named `portalcast` in the install folder instead of `node`.

`portalcast.iss`

- `[Run]`: `portalcast.exe --init-config`; the start-up task runs `portalcast.exe --keep --log-file ...`. The task is written
  anew by every install, so an old one is replaced.
- `PrepareToInstall` and `[UninstallRun]`: see "Updating an old package".
- The firewall rule is for the port and stays.

`portalcast.ico`, `app.manifest`: no change. The C runtime is built into the program (`+crt-static`), so no other installer
has to run first.

### macOS: `packaging/macos/`

- `PortalCastServer.swift`: `nodeBin` and `launcher` become `program`; the agent's arguments are
  `[program, "--log-file", log]`, its working folder the one with the program. No `--keep`: launchd restarts it (`KeepAlive`).
- When the app opens it compares the agent on the disk with the one it would write, and writes and loads it again when they
  differ. Today it writes one only when there is none, and an agent of an old version names files the new app does not have.
- `build-dmg.sh`: signs the program and then the app, when there is a certificate; its text about the first opening follows.
  The program is built for macOS 11, as the app (`MACOSX_DEPLOYMENT_TARGET`).

### `.github/workflows/release.yml`

- The five machines stay. In place of "Install and build", "Fetch Node.js" and the smoke test's launcher:
  - Linux: the `rust` stage of the Dockerfile, and the program copied out of it. One recipe for the image and the packages.
  - Windows and macOS: the toolchain of `rust-toolchain.toml`, `cargo build --release --locked` with
    `-C target-feature=+crt-static` or `MACOSX_DEPLOYMENT_TARGET=11.0`. The crates are kept between runs by `Cargo.lock`.
- The OpenSubtitles key comes from the same secret, given to the Rust build.
- "Version" reads `Cargo.toml`. A tag that is not its version ends the job: the program says its own version.
- The Linux machines also make the `.rpm`.
- `build-bundle.mjs` needs only the Node the machine has; no `npm ci`.

### `README.md`

"Without Docker": no longer "with Node.js included", the `.rpm` (Fedora, openSUSE), and what the archives need to start.

## Sizes

Estimates unless marked: the release job prints the real ones, and they replace these.

| | Now | Then |
|---|---|---|
| Node.js | about 100 MB (Windows x64: 103 MB, measured 2026-12-22 with 26.7) | – |
| Server code and its database driver | about 11 MB | 15 to 25 MB, all in the program |
| Web app | 3.2 MB (measured) | the same |
| Installed | about 115 MB | 20 to 30 MB |
| Installer or archive | 30 to 45 MB | 8 to 13 MB |
| Files | several hundred | under a hundred, nearly all of the web app |

## Updating an old package

Nothing here names a folder with settings or data. Those are `C:\ProgramData\PortalCast`,
`~/Library/Application Support/PortalCast`, `/etc/portalcast` and `/var/lib/portalcast`, outside the install folders. The
first start brings the database up to date and makes a copy of it before (`rust/src/start_up.rs`).

| | Ends the old process | Removes the old files |
|---|---|---|
| `.deb` | the old package's own script stops the service before the files change | dpkg removes what the new package no longer has |
| `.rpm` | first of its kind: nothing old | – |
| Windows | `PrepareToInstall`, in this order: the app, the start-up task, then `node` and `portalcast` processes whose path is in the install folder, and waits up to 10 s until they are gone. No other Node.js program is touched | `[InstallDelete]`, below |
| macOS | the new app unloads the old agent (`launchctl bootout`), which ends its Node | the old app is replaced as a whole |
| Archives | by hand | unpack into a new folder. Settings and data are found where they were, but for a database with a relative `SQLITE_DB_PATH`: it lies in the old folder's `app`, and its whole path belongs into the settings file first. The log says at the start when no database is where the file leads |

**Windows, what is deleted**, and only when `launcher.js` is in the install folder:

1. `node\` as a whole.
2. In `app\`: `dist\`, `public\`, `node_modules\`, `package.json`.
3. `app\` only if it is empty then. A relative path in the settings file was relative to it, so something of the user's may
   be there. The setup then says so, and what to change in the settings.
4. `launcher.js`.

A relative `SQLITE_DB_PATH` counted from `app`: a database that is there is found and used. Other relative paths in the settings
file count from the install folder afterwards (`/opt/portalcast` on Linux). The release notes say so.

**The way back:** the old installer over the new one. It brings back its own files; the program stays beside them unused
until the uninstaller takes it. The copy from the first start is in the backup folder for a database that the old version
should have as it was.

## What the release job proves

On each of the five machines, with the finished package and not with the folder it was made from:

1. **Install:** `dpkg -i`; the `.rpm` in a Fedora container; the `.exe` with `/VERYSILENT`, once as an app and once as the
   background task; the `.dmg` mounted and the app copied. The archives are unpacked.
2. **Start** as the package starts it. `/api/health` answers within 60 s, FIRST-RUN.txt is there, `--version` is the tag's.
3. **First admin:** `POST /api/auth/setup`; a second one is refused.
4. **Sign in** with it, and load the page and one file of the web app.
5. **Play a local file:** a film of a few seconds made by ffmpeg, in a library folder; scan, open, read it in two ranges, and
   compare its bytes.
6. **Stop** the package's own way. The process is gone within 10 s, the log's last lines are there, the port is free, and the
   next start finds the admin.
7. **End it hard** once: it comes back by itself (systemd, the agent, `--keep`).
8. **Update:** the last release with Node installed, an admin and a film in it, a line of the settings file changed, and once a
   database elsewhere by `SQLITE_DB_PATH`. Then the new
   package over it: the same admin signs in, the film plays, the settings file is byte for byte the same, no Node process of the
   install folder runs, and the old folders are gone. A file put into `app\` before is still there.
9. **Remove:** settings and data stay.

A service in a container has no systemd; there step 2 runs the command of the unit file as its user. The Ubuntu machines have
systemd and run the real unit.

## What only a real machine shows

- Windows: SmartScreen and virus scanners with a new program; the background task after a restart, with nobody signed in;
  sleep and waking; a user without administrator rights; the night's jobs at the PC's own hour; the window, tray and "Start with
  Windows".
- macOS: the first opening of a downloaded app; the agent after signing in again; the update by dragging the app; a folder on
  another disk, for which macOS asks for permission.
- Linux: a Raspberry Pi with an SD card; Fedora with SELinux on.
- Everywhere: a large database at its first start, and playing to a TV through the firewall.

## To decide

1. **Windows signing.** Unsigned, SmartScreen warns at each new version. A certificate or a signing service costs money every
   year and needs a proven identity. Who holds it, and does the release job sign?
2. **macOS signing.** An Apple developer membership allows signing and notarizing. Without it the program is signed "ad hoc"
   (Apple silicon starts nothing without), and people open the app the long way the first time.
3. **`.rpm` signing.** An own GPG key, or checksums only, as for the `.deb` today.
4. **Windows on ARM and Linux on 32-bit ARM:** no packages now, and none planned here.
5. **One release with both kinds** of packages, or only the new ones, with the last release as the way back.

## Order

1. Step one is in and changes nothing by itself.
2. The release workflow by hand ("Run workflow", files only) with the new packages, until the nine checks pass everywhere.
3. A pre-release; the real machines above.
4. The release. The old files of `packaging/` go in the same commit as the new ones.
