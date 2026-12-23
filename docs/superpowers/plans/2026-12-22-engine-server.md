# Engine on an Always-On Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the strategy engine (rewards-live, live, same wallet) 24/7 on a Hetzner server in Helsinki, with the Mac unable to start a second engine.

**Architecture:**
- A new `[engine] host` setting makes `engine::run` refuse to start on any other machine. This guards both front ends, the TUI and `poly engine run`.
- Two shell scripts do the server side. `scripts/server-setup.sh` provisions a fresh Ubuntu box once. `scripts/deploy.sh` ships the pushed HEAD, builds it on the box and restarts the systemd user service.
- The move copies the ledger snapshot, modes and config, then starts the service.

**Tech Stack:** Rust 1.91 (the existing crate), bash, systemd user units, ufw, unattended-upgrades, Ubuntu 24.04.

**Spec:** `docs/superpowers/specs/2026-12-22-engine-server-design.md`

**Status (2026-12-23):** paused after Task 3. Max hosts the server only if the next few days of `rewards-live` on the Mac are positive. Resume at Task 1, step 4, once Max has created the server and sent its IPv4 address.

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
  - The Hetzner account and server are his to create (they need his payment details).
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

---

### Task 1: SSH key and aliases (Max's OK first)

**Files (outside the repo):** create `~/.ssh/id_ed25519_poly` and `~/.ssh/id_ed25519_poly.pub`; append to `~/.ssh/config`.

- [x] **Step 1: Get Max's yes to create the key.**
- [x] **Step 2: Create the key.** Run `ssh-keygen -q -t ed25519 -N "" -C poly-engine-server -f ~/.ssh/id_ed25519_poly`.
  It has no passphrase, because the wallet key already sits unencrypted in `~/.poly/config.toml` and deploys must run unattended.
- [x] **Step 3: Show Max the public key** (`.pub` only) and the Hetzner steps:
  - Cloud → new project → Add server.
  - Location Helsinki, image Ubuntu 24.04, a 4 GB type (CAX11 or CX23).
  - SSH key: paste. Backups on. Name `poly`.
  - Create the server and send the IPv4.
- [ ] **Step 4: Append both aliases to `~/.ssh/config`.**
  - Each takes `HostName <ip>`, `IdentityFile ~/.ssh/id_ed25519_poly`, `IdentitiesOnly yes` and `ServerAliveInterval 30`.
  - `poly` takes `User poly`; `poly-root` takes `User root`.
- [ ] **Step 5: Verify.** `ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new poly-root true` exits 0.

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

### Task 4: Provision the server (engine not started)

- [ ] **Step 1: Geoblock check, before anything else.** Run `ssh poly-root 'curl -s https://polymarket.com/api/geoblock'` and print only `blocked` and `country`.
  - It must show false and FI. Otherwise stop and tell Max: delete the server and try UpCloud Helsinki.
  - Also, `curl -s https://clob.polymarket.com/time` answers.
- [ ] **Step 2: Run the setup.** Run `scp scripts/server-setup.sh poly-root: && ssh poly-root bash server-setup.sh`; the last line is `SETUP_OK`.
  - `ssh poly true` works.
  - `sshd -T` shows `passwordauthentication no` and `permitrootlogin without-password`.
  - `ufw status` shows OpenSSH only.
  - `timedatectl` shows Europe/Vienna.
- [ ] **Step 3: Build on the box.** Run `scripts/deploy.sh`. It prints `DEPLOYED`, and `ssh poly '~/.cargo/bin/poly --version'` matches `Cargo.toml`.
- [ ] **Step 4: Copy the keys (Max's yes first).**
  - `scp ~/.poly/config.toml poly:.config/poly/config.toml`, then `ssh poly chmod 600 .config/poly/config.toml`.
  - The contents are never printed.
- [ ] **Step 5: Copy the config.**
  - Back up the Mac's file to `strategies.toml.bak-2026-12-22-host`.
  - Copy it to the server with `host = "poly"` added under `[engine]`, mode 600.
- [ ] **Step 6: Verify (the service is still not enabled).**
  - `ssh poly 'poly engine status'` parses.
  - `ssh poly 'poly balance'` (masked) shows the same pUSD as on the Mac.

### Task 5: The move (Max's go first)

- [ ] **Step 1: Pre-checks.**
  - Max says go, and the Mac's TUI is closed.
  - Back up the ledger: `sqlite3 ~/.local/share/poly/engine.db ".backup ~/.local/share/poly/engine.db.bak-2026-12-22-move"`.
- [ ] **Step 2: Stop the Mac's engine.**
  - Run `launchctl bootout gui/$(id -u)/com.poly.engine`. Afterwards `pgrep -f "poly engine run"` is empty.
  - Move the plist to `~/.config/poly/com.poly.engine.plist.disabled`.
- [ ] **Step 3: Pin the Mac.**
  - Add `host = "poly"` under `[engine]` in the Mac's `strategies.toml`.
  - `poly engine run --once` on the Mac fails with `the engine runs on poly, not on …`.
- [ ] **Step 4: Copy the ledger.**
  - Snapshot with `sqlite3 engine.db ".backup <scratch>/engine-move.db"`.
  - `scp` the snapshot and `strategies_state.json` to `poly:.local/share/poly/`, mode 600.
  - The counts of `intents`, `fills`, `accruals` and open `resting` rows match on both sides.
- [ ] **Step 5: Start the server's engine.**
  - Run `ssh poly 'systemctl --user enable --now poly-engine'`.
  - Within 2 min, the log shows `rewards-live (rewards) — live` and keeps or replaces the open quotes, with no `Network error` or `ledger:` lines.
- [ ] **Step 6: Check from the Mac.**
  - `poly orders` lists the quotes the server's ledger holds as open.
  - Today's exchange count still rises over the next ticks.
- [ ] **Step 7: Record the new setup.**
  - Update memory `rewards_pilot.md` and the reinstall memory: the engine runs on `poly`, checks go over ssh, the log is at `~/poly-engine.log`, and deploys use `scripts/deploy.sh`.
  - Tell Max that `ssh -t poly poly` opens the TUI.
