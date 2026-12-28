# Engine on an Always-On Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the strategy engine (rewards-live, live, same wallet) 24/7 on an UpCloud server in Helsinki, with the Mac unable to start a second engine.

**Architecture:**
- A new `[engine] host` setting makes `engine::run` refuse to start on any other machine. This guards both front ends, the TUI and `poly engine run`.
- Two shell scripts do the server side. `scripts/server-setup.sh` provisions a fresh Ubuntu box once. `scripts/deploy.sh` builds the pushed HEAD on the Mac (in Docker, `scripts/build-linux.sh`), sends the binary and restarts the systemd user service.
- The move copies the ledger snapshot, modes and config, then starts the service.
- `scripts/backup-engine.sh` copies the ledger, modes and strategies back to the Mac every day, in place of paid server backups.

**Tech Stack:** Rust 1.91 (the existing crate), bash, Docker on the Mac, systemd user units, ufw, unattended-upgrades, Ubuntu 24.04.

**Spec:** `docs/superpowers/specs/2026-12-22-engine-server-design.md`

**Status (2026-12-28):** The engine runs on the server (UpCloud Helsinki, Starter 1 GB, free trial) since 10:26, with the keys there and every strategy on paper or off, as it was on the Mac. `rewards-live` went to paper on 27 December, 17:33, and holds no shares and no orders; Max switches it back to live in the TUI there (`ssh -t poly poly`). Open: Task 6, before the trial ends.

## Global Constraints

- Server location: `GET https://polymarket.com/api/geoblock` from the box must return `"blocked": false` and `"country": "FI"`, checked before anything else is installed.
- Names: the server and its hostname are `poly`, the Unix user is `poly`, and the SSH aliases are `poly` (user poly) and `poly-root` (root, setup only). The unit is `poly-engine.service`.
- Server timezone `Europe/Vienna`. The log is `~/poly-engine.log` on the box.
- Server paths match the Mac's: `~/.config/poly/strategies.toml`, `~/.local/share/poly/{engine.db,strategies_state.json}`, keys in `~/.config/poly/config.toml`. All are mode 600.
- Secrets never reach output. Never `cat` a config or key file, and mask `0x…` addresses in any command output.
- Ask Max first, each time:
  - creating the SSH key;
  - copying the key file to the server;
  - the moment of the switch.
  - The UpCloud account and server are his to create (they need his payment details).
- Repo rules (CLAUDE.md):
  - Run `cargo fmt`; the pre-push hook runs `scripts/ci.sh`.
  - Stage explicit paths.
  - Commit subjects take a lowercase conventional prefix, with no Co-Authored-By trailer.
  - README, CHANGELOG and CLAUDE.md change in the same commit as the code.
  - Push with `export PATH="/opt/homebrew/bin:$PATH"` first.

## Review Focus

1. **The Mac's TUI opened after the move** must not start an engine. Pinned by `run_refuses_another_host_without_taking_the_lock` (Task 2) and the `poly engine run --once` check in Task 5.
2. **Hostname spellings.** macOS adds `.local`, case can differ, and `hostname` can fail. The compare uses the short name in any case, and an empty name never matches. Pinned by `the_engine_runs_only_on_its_host` (Task 2).
3. **A Helsinki IP that geolocates to Germany** would get every new order rejected. Pinned by the geoblock check, the first step of Task 4.
4. **A forked or partial ledger.** The Mac's engine might still write, or the WAL might not be checkpointed. Pinned by stopping the engine first, `.backup`, and the row-count comparison (Task 5).
5. **Deploying code that skipped CI** (unpushed HEAD). Pinned by the refusal test in Task 3.
6. **The end of the trial.** Without a deposit UpCloud removes the server, and nothing can be exported from it any more. Pinned by the daily copy (Task 5, step 8) and Task 6.

---

### Task 1: SSH key and aliases (Max's OK first)

**Files (outside the repo):** create `~/.ssh/id_ed25519_poly` and `~/.ssh/id_ed25519_poly.pub`; append to `~/.ssh/config`.

- [x] **Step 1: Get Max's yes to create the key.**
- [x] **Step 2: Create the key.** Run `ssh-keygen -q -t ed25519 -N "" -C poly-engine-server -f ~/.ssh/id_ed25519_poly`.
  It has no passphrase, because the wallet key already sits unencrypted in `~/.poly/config.toml` and deploys must run unattended.
- [x] **Step 3: Show Max the public key** (`.pub` only) and the UpCloud steps:
  - Sign up from the page that offers €200 for 30 days; UpCloud's standard trial is 7 days and €10. The trial starts with the card check, not with the sign-up, and the banner at the top of the Control Panel shows its length.
  - Deploy server: location Helsinki (Stockholm if the trial locks it), plan Starter 1 GB, Ubuntu Server 24.04 (26.04 passed the same rehearsal), automated backups off.
  - SSH key: add new, paste. Hostname `poly` (`poly.example.com` works too).
  - Send the IPv4.
- [x] **Step 4: Append both aliases to `~/.ssh/config`.**
  - Each takes `HostName <ip>`, `IdentityFile ~/.ssh/id_ed25519_poly`, `IdentitiesOnly yes` and `ServerAliveInterval 30`.
  - `poly` takes `User poly`; `poly-root` takes `User root`.
- [x] **Step 5: Verify.** `ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new poly-root true` exits 0.

### Task 2: `[engine] host` keeps the engine on one machine

**Files:**
- Modify: `src/engine/registry.rs` (`EngineConfig`).
- Modify: `src/engine/mod.rs` (the check in `run`, and the tests module).
- Docs: `README.md` (the `[engine]` block at about line 288), `CHANGELOG.md` (Unreleased → Added), `CLAUDE.md` (the `mod.rs` line of the architecture tree).

**Interfaces:**
- Produces:
  - `EngineConfig.host: Option<String>`, TOML `[engine] host = "poly"`, default `None`.
  - `pub fn runs_here(host: Option<&str>, here: &str) -> bool` in `engine/mod.rs`.
  - `fn this_host() -> String`: the trimmed stdout of the `hostname` command, `""` on any failure, with no new dependency.
  - `run()` returns `Err(format!("the engine runs on {host}, not on {here}"))` before it claims the lock.

**As built (d27cff3):** also `pub fn runs_elsewhere(cfg: &EngineConfig) -> Option<String>`. On another machine the TUI starts no engine, and the Strategies tab and `poly engine status` (JSON `runs_on`) say "Engine runs on <host>". The run test checks that no lock file or ledger was created.

- [x] **Step 1: Write the failing tests** in `engine::tests`.
  - `the_engine_runs_only_on_its_host`:
    - `runs_here(None, "x")` is true.
    - `runs_here(Some("poly"), "poly")` is true.
    - `runs_here(Some("poly"), "POLY.local")` is true.
    - `runs_here(Some("poly"), "Maximilians-MacBook-Pro.local")` is false.
    - `runs_here(Some("poly"), "poly2")` is false.
    - `runs_here(Some("poly"), "")` is false.
  - `run_refuses_another_host_without_taking_the_lock` (tokio):
    - Set up: `EnginePaths::under(tmp, tmp)` and `EngineConfig { host: Some("no-such-host".into()), market_ws_url: None, ..Default::default() }`.
    - Run it with no instances, `PolyClient::new_test("http://127.0.0.1:9", …)` and `max_ticks = Some(1)`.
    - The error contains `"runs on no-such-host"`, and `claim(&paths.lock)` succeeds afterwards.
  - `the_engine_table_reads_host`: `load_instances` on a `strategies.toml` holding `[engine]\nhost = "poly"` gives `cfg.host == Some("poly")`.
- [x] **Step 2: Run the tests to see them fail.** `cargo test --lib engine::tests::the_engine` and `cargo test --lib engine::tests::run_refuses` fail to compile, because neither `host` nor `runs_here` exists yet.
- [x] **Step 3: Implement.**
  - Add the field with a doc comment.
  - `runs_here` compares the text before the first `.` of each name, case-insensitively.
  - The check is the first statement of `run`.
- [x] **Step 4: Run the tests to see them pass**, then `cargo test --lib engine` (104+ pass) and `cargo fmt`.
- [x] **Step 5: Docs.**
  - README: add `host = "poly"   # run only on the machine with this hostname; unset: any` to the `[engine]` block.
  - CHANGELOG Added: "**`[engine] host` pins the engine to one machine.** Elsewhere `poly engine run` and the TUI refuse to start it, so a second machine can't trade the same wallet."
  - CLAUDE.md: mention `[engine] host` beside the single-runner lock.
- [x] **Step 6: Commit, push and install.**
  - `git add -- src/engine/registry.rs src/engine/mod.rs README.md CHANGELOG.md CLAUDE.md`
  - `git commit -m "feat(engine): pin the engine to one machine with [engine] host"`
  - Push (the hook runs CI), then run `cargo install --path . --locked --target-dir target`.
  - Do not restart the Mac's engine; nothing sets `host` yet.

### Task 3: Server setup and deploy scripts

**Files:**
- Create: `scripts/server-setup.sh` and `scripts/deploy.sh` (both executable).
- Docs: README (a new "Running the engine on a server" section after the strategies config), CLAUDE.md (one line under Workflow), CHANGELOG Added.

**Interfaces:**
- `server-setup.sh` runs as root on the box: `scp scripts/server-setup.sh poly-root: && ssh poly-root bash server-setup.sh`. It is idempotent, and on success its last line is `SETUP_OK`.
- `deploy.sh [ssh-host]`, default `poly`, runs on the Mac. Its last line is `DEPLOYED <short-sha> <poly --version>`.

**As built (d497ea6):** the unit has no `network-online.target` (a user unit can't order itself on a system target, and the engine retries without network anyway). `cmake` is installed in case `aws-lc-sys` needs it. The setup script is copied over and run rather than piped into `bash -s`, where a command that reads stdin could swallow the rest of it.

**Since 2026-12-26 (Task 3b)** the server compiles nothing: what the steps below say about Rust, `cargo` and `~/src` is how it was first built.

- [x] **Step 1: Write the refusal test.** In a throwaway clone (`git clone -q . "$T" && cd "$T" && git commit -q --allow-empty -m t`), `scripts/deploy.sh` must exit non-zero, print `HEAD is not on origin/main`, and make no SSH call.
- [x] **Step 2: Write `server-setup.sh`, in this order:**
  1. `timedatectl set-timezone Europe/Vienna`.
  2. `apt-get` update and upgrade, then install `build-essential pkg-config sqlite3 unattended-upgrades ufw logrotate curl ca-certificates`, non-interactive.
  3. Turn unattended-upgrades on.
  4. Write `/etc/ssh/sshd_config.d/10-poly.conf` with `PasswordAuthentication no`, `KbdInteractiveAuthentication no` and `PermitRootLogin prohibit-password`, then reload ssh.
  5. `ufw allow OpenSSH`, then `ufw --force enable`.
  6. Create user `poly` with no password, and give it root's `authorized_keys`.
  7. `loginctl enable-linger poly`.
  8. As `poly`, install rustup if it is missing: `--profile minimal -y`, stable at 1.91 or later.
  9. Create `~/.config/poly` and `~/.local/share/poly`, both mode 700.
  10. Write the user unit `~poly/.config/systemd/user/poly-engine.service`:
      - `After=`/`Wants=network-online.target`;
      - `ExecStart=%h/.cargo/bin/poly engine run`;
      - `Restart=always`, `RestartSec=60`;
      - stdout and stderr `append:%h/poly-engine.log`;
      - `WantedBy=default.target`.

      Run `daemon-reload`, but do not enable it.
  11. Write `/etc/logrotate.d/poly-engine`: weekly, rotate 8, compress, copytruncate, missingok.
- [x] **Step 3: Write `deploy.sh`, in this order:**
  1. `git merge-base --is-ancestor HEAD origin/main`, or refuse.
  2. `git archive HEAD | ssh $H 'rm -rf ~/src/poly-v2 && mkdir -p ~/src/poly-v2 && tar -x -C ~/src/poly-v2'`.
  3. `ssh $H 'cd ~/src/poly-v2 && ~/.cargo/bin/cargo install --path . --locked --force --target-dir ~/target'`.
  4. If `systemctl --user is-enabled poly-engine`, restart it and check `is-active` after 5 s. Otherwise say "installed; the engine service is not enabled".
- [x] **Step 4: Verify.**
  - `bash -n` passes on both scripts.
  - The Step 1 refusal test passes.
  - `scripts/deploy.sh no-such-host` from this checkout (HEAD pushed) gets past the check and fails at ssh.
- [x] **Step 5: Docs, then commit and push.** Commit as `feat(scripts): set up and deploy the engine on a server`.

### Task 3b: Build on the Mac, for a server with 1 GB (2026-12-26)

The engine needs about 50 MB. The 4 GB were only for compiling, so the Mac compiles instead.

- [x] **Step 1: `scripts/build-linux.sh <source-dir> <output-file>`**, shared with `release.sh`. It builds in `rust:1.91-bookworm` (glibc 2.36; Ubuntu 24.04 has 2.39). The target dir is a Docker volume: a folder shared from macOS cuts file times to the second, and Cargo then rebuilt 212 of 348 crates every time. First build 2.5 min, later ones about 25 s.
- [x] **Step 2: `deploy.sh`** sends the binary as `~/.local/bin/poly.new`, runs it once there, and only then replaces `poly`. `server-setup.sh` drops Rust and the compiler packages and links `/usr/local/bin/poly`, since `ssh poly poly …` reads no profile.
- [x] **Step 3: `scripts/backup-engine.sh`**, one archive a day (1.4 MB), the latest 30.
- [x] **Step 4: `[tui] snapshots = false`.** A TUI left open on the server would write about 320 MB of market snapshots a day to its 10 GB disk.
- [x] **Step 5: Rehearse it all on a container** with systemd, SSH, 1 GB of memory and one core, using a snapshot of the real ledger and `strategies.toml`, every mode on paper and no keys:
  - Setup (twice), deploy, the copy of ledger and config, and start. The row counts and `poly engine report` match the Mac's.
  - `kill -9`: the engine is back after 60 s. Reboot: it is back without a login. The whole server uses about 100 MB.
  - Refused with an error, and the running program left alone: an unpushed HEAD and a binary that can't run there. An engine that doesn't stay up fails the deploy.
  - Backup: a repeat does nothing, the 31st copy drops the oldest, and an unreachable server or a damaged ledger leaves the good copies alone.
  - A package installer that is still busy, as on a new server: the setup waits for it, up to 10 minutes.
  - The same on Ubuntu 26.04, and a dry run of `release.sh` with the upload stubbed out.
  - Only in the container: Rosetta can't run systemd 255, so Ubuntu runs as arm64 with the x86-64 libraries of the same release beside it. `systemd-binfmt` must be masked, or it removes Docker's x86-64 emulation. The first `timedatectl set-timezone` moves Docker's clock by an hour; a real server uses that one-time kernel shift up while booting.

### Task 4: Provision the server (engine not started)

- [x] **Step 1: Geoblock check, before anything else.** Run `ssh poly-root 'curl -4 -s https://polymarket.com/api/geoblock'` and print only `blocked` and `country`. If the server has an IPv6 address, repeat it with `-6`: the engine may use either.
  - It must show false and FI. Otherwise stop and tell Max: delete the server and try UpCloud Stockholm (Sweden is on no list either).
  - Also, `curl -s https://clob.polymarket.com/time` answers.
  - 2026-12-28: `false` and `FI` over IPv4 and IPv6. The exchange, Gamma and the market WebSocket answer, and the clocks agree within 1 s.
- [x] **Step 2: Run the setup.** Run `scp scripts/server-setup.sh poly-root: && ssh poly-root bash server-setup.sh`; the last line is `SETUP_OK`.
  - If `apt-get update` stops it with a lock error, the server is busy with its first updates: run it again a minute later.
  - `ssh poly true` works.
  - `sshd -T` shows `passwordauthentication no` and `permitrootlogin without-password`.
  - `ufw status` shows OpenSSH only.
  - `timedatectl` shows Europe/Vienna and a synchronized clock, and `date +%s` agrees with the Mac's within 2 s: order signatures and the reward day depend on it.
  - `ssh poly-root reboot` once. It comes back, and any pending kernel update is in.
  - 2026-12-28: all as listed, except that no time server answered. UpCloud's trial firewall lets their answers through only to port 123, and Ubuntu's own service asks from a random port. The setup now installs `chrony` with `acquisitionport 123` and waits for it; after a reboot the clock is right within 30 s.
- [x] **Step 3: Install the program.** With Docker running, run `scripts/deploy.sh`. It prints `DEPLOYED`, and `ssh poly poly --version` matches `Cargo.toml`.
- [x] **Step 4: Copy the keys (Max's yes first).** Only needed once a strategy is to go live. Without them, write a `config.toml` that holds just the `[tui]` table.
  - The Mac's file has only an `[auth]` table (check with `grep '^\[' ~/.poly/config.toml`), so the snapshot switch goes on the end: `{ cat ~/.poly/config.toml; printf '\n[tui]\nsnapshots = false\n'; } | ssh poly 'umask 077; cat > ~/.config/poly/config.toml'`.
  - The contents are never printed.
- [x] **Step 5: Copy the config.**
  - Copy it to the server with `host = "poly"` added under `[engine]`, mode 600.
- [x] **Step 6: Verify (the service is still not enabled).**
  - `ssh poly 'poly engine status'` parses.
  - `ssh poly 'poly balance'` (masked) shows the same pUSD as on the Mac.
  - 2026-12-28, tried without keys in a throwaway data folder. With the Mac's modes, all on paper: a first pass of about 30 s, 1,062 requests in 75 s, none refused. With all twelve strategies on paper and an empty ledger, the first pass took 174 s, and Polymarket's trade history refused 84 requests for a while (429), because every reward market gets looked through.

### Task 5: The move (Max's go first)

- [x] **Step 1: Pre-checks.**
  - Max says go, and the Mac's TUI is closed.
  - Back up the ledger: `sqlite3 ~/.local/share/poly/engine.db ".backup $HOME/.local/share/poly/engine.db.bak-<date>-move"`.
- [x] **Step 2: Stop the Mac's engine.**
  - Run `launchctl bootout gui/$(id -u)/com.poly.engine`. Afterwards `pgrep -f "poly engine run"` is empty.
  - Move the plist to `~/.config/poly/com.poly.engine.plist.disabled`.
- [x] **Step 3: Pin the Mac.**
  - Back up the Mac's file to `strategies.toml.bak-<date>-host`.
  - Add `host = "poly"` under `[engine]` in the Mac's `strategies.toml`.
  - `poly engine run --once` on the Mac fails with `the engine runs on poly, not on …`.
- [x] **Step 4: Copy the ledger.**
  - Snapshot with `sqlite3 engine.db ".backup <scratch>/engine-move.db"`.
  - `scp` the snapshot and `strategies_state.json` to `poly:.local/share/poly/`, mode 600.
  - The counts of `intents`, `fills`, `accruals` and open `resting` rows match on both sides.
- [x] **Step 5: Start the server's engine.**
  - Run `ssh poly 'systemctl --user enable --now poly-engine'`.
  - Within 2 min, the log shows `rewards-live (rewards) — live` and keeps or replaces the open quotes, with no `Network error` or `ledger:` lines.
- [x] **Step 6: Check from the Mac.**
  - `poly orders` lists the quotes the server's ledger holds as open.
  - Today's exchange count still rises over the next ticks.
- [x] **Step 7: Record the new setup.**
  - Update memory `rewards_pilot.md` and the reinstall memory: the engine runs on `poly`, checks go over ssh, the log is at `~/poly-engine.log`, and deploys use `scripts/deploy.sh`.
  - Tell Max that `ssh -t poly poly` opens the TUI.
- [x] **Step 8: Copy the server's ledger to the Mac daily.**
  - Write `~/Library/LaunchAgents/com.poly.backup.plist`: `ProgramArguments` `/Users/maximilian/poly-v2/scripts/backup-engine.sh`, `RunAtLoad` true, `StartInterval` 3600, output to `~/Library/Logs/poly-backup.log`. Load it with `launchctl bootstrap gui/$(id -u) <plist>`.
  - Today's archive appears in `~/.local/share/poly/server-backups/`, and its ledger has the server's row counts.

**As done (2026-12-28):** stopped on the Mac at 10:25:12, running on the server at 10:26:17. Nothing was live, so Step 6 had no orders to compare.
- The ledger was backed up once, after the stop, and that file is the one that was copied. Both sides hold 7,208 intents, 592 fills, 1,334 accruals and 6,283 resting orders, 8 of them open.
- One SSH connection timed out during the copy. 24 quick ones afterwards all went through, so the cause is unknown; the copy was repeated over one shared connection.
- With the keys there, `poly balance` and `poly orders` give the same answers on both machines.
- After a restart of the server the engine came back by itself, 27 s after the boot, and the clock synchronized within 90 s.

### Task 6: Before the trial ends (Max decides)

The trial ends on 27 January 2027, about 9:00 (the Control Panel's banner said 29 days 23 hours on 28 December). Ask Max by 24 January, with what the server's days earned.

- [ ] **Keep it:** Max deposits €10 under Billing (UpCloud refunds a first payment for 30 days). Everything stays as it is.
- [ ] **Or move back, at least a day before the end:**
  1. `ssh poly 'systemctl --user disable --now poly-engine'`.
  2. Delete today's archive, run `scripts/backup-engine.sh` for a fresh one, and unload `com.poly.backup`.
  3. Back up the Mac's `engine.db`, delete its `-wal` and `-shm`, and put the archive's `engine.db`, `strategies_state.json` and `strategies.toml` in their place, the last one without its `host` and `ping_url` lines. Pause the check "poly engine" at Healthchecks.io (its alert emails Max 15 minutes after the engine's last round, and a Mac that sleeps would set it off).
  4. Put `com.poly.engine.plist` back and load it. The log shows the open quotes kept or replaced, as in Task 5, step 5.
  5. Max deletes the server.
