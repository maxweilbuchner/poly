# Running the engine on an always-on server

Approved by Max on 2026-12-22 ("Go, same wallet"). On 2026-12-26 he picked
UpCloud over Hetzner, whose cheap types were sold out; the server shrank from
4 GB to 1 GB, since only compiling needed the rest. The sections below say what
is built now.

## Why

`rewards-live` loses UTC days to the Mac, not to the strategy. 17–20 Dec all
ended under the $1 payout floor ($0.98, $0.82, $0.92, $0.00). On 18 Dec the
Mac slept about 8 hours. From 19 Dec 18:27 to 21 Dec 06:27 CET it had no
internet. Polymarket also refuses new orders from Germany, France, Italy and
other countries Max travels through. A server in an unrestricted country
quotes around the clock wherever Max is.

## Goals

- The engine runs 24/7 on a rented Linux server, with the same strategies,
  ledger and wallet.
- Max watches it as now (TUI, Strategies tab) over SSH. Claude deploys fixes
  and runs checks over SSH.
- Only one engine ever trades the wallet.

## Non-goals

- No change to the strategies or their settings.
- No second wallet. Max chose the same wallet; revisit once the bot holds more
  than a couple of hundred dollars.
- No remote ledger view in the Mac's TUI. No phone access, alerts or
  monitoring service in this round.
- The snapshot collector (`poly.db`, 40 GB) stays on the Mac. The engine does
  not use it.

## Anti-goals

- Two engines quoting the same wallet, for example the Mac's TUI starting one
  beside the server.
- A server in a country where Polymarket refuses new orders.
- Losing or forking the ledger (`engine.db`) during the move.
- The wallet key or API secrets passing through chat or logs.

## Constraints

- **Location.** Polymarket's restricted lists come from
  <https://docs.polymarket.com/api-reference/geoblock>, read 2026-12-22.
  - Germany, France, Italy, Poland, the UK, the US and others are close-only on
    the API as well as on the website.
  - Finland, Austria and Sweden are on no list.
  - The box itself is checked with `GET https://polymarket.com/api/geoblock`
    before anything else.
- **Portability.** The engine uses 68 MB of RAM and about 0% CPU. It uses
  rustls and bundled SQLite (no OpenSSL), and none of its code is Mac-only.
- **Restarts.** Live orders are GTD (1 h) and are resumed from `engine.db`
  after a restart. A short gap during the move leaves them resting, unwatched.
- **Config parsing.** `[engine]` in `strategies.toml` is `deny_unknown_fields`.
  A new key needs the new binary installed first.

## Approaches considered

1. **A rented server in an unrestricted country (chosen).**
   - For: always on, and independent of where Max travels.
   - Against: €3.60 a month, and the wallet key lives on a third-party host.
2. **An always-on box at home.**
   - For: no hosting bill, and a home IP.
   - Against: home internet and power still fail, and Max is away.
3. **Keep the Mac, plugged in and awake.**
   - For: no new host.
   - Against: it still stops when it loses internet (36 h on 19–21 Dec) or
     travels into a restricted country.

For the wallet, Max chose the **same wallet** over a bot-only wallet.

- A bot-only wallet would bound the risk and keep the ledger clean.
- It would also need a new key, API key and approvals, and cash moved to it by
  hand.

## Design

- **Server.**
  - UpCloud, Helsinki, the Starter plan with 1 GB, 1 core and 10 GB of disk,
    Ubuntu 24.04. Free for a 30-day trial, then €3.60 a month with VAT.
  - No paid backups. The Mac keeps a daily copy of the ledger, the modes and
    `strategies.toml` (`scripts/backup-engine.sh`).
  - The server is named `poly`, which also sets its hostname.
  - The geoblock check must report `blocked: false` and `country: FI`.
    Otherwise delete the server and try UpCloud Stockholm.
- **Access.**
  - A new key on the Mac, `~/.ssh/id_ed25519_poly`, with the alias `poly` in
    `~/.ssh/config`.
  - Key-only login, no passwords.
  - The firewall allows SSH only.
  - Unattended security upgrades.
  - Timezone Europe/Vienna, so the engine log reads in CET as it does today.
- **Runner.**
  - User `poly` runs the engine as a systemd user service,
    `poly-engine.service`, with lingering on.
  - It starts at boot, restarts 60 s after a crash, and appends to
    `~/poly-engine.log`, rotated weekly.
  - The file layout matches the Mac: `~/.config/poly/strategies.toml` and
    `~/.local/share/poly/{engine.db,strategies_state.json}`.
  - Keys live in `~/.config/poly/config.toml`, mode 600.
- **Deploy.**
  - `scripts/deploy.sh` builds the pushed HEAD (`git archive`) for Linux on
    the Mac, in Docker, sends the binary and restarts the service. A binary
    that can't run on the server never replaces the one that does.
  - `scripts/server-setup.sh` provisions a fresh box once: packages,
    firewall, user, the unit file and logrotate.
- **One engine only.**
  - A new key in `strategies.toml`: `[engine] host = "poly"`.
  - `engine::run` refuses to start when this machine's short hostname differs.
    So on the Mac, neither the TUI nor `poly engine run` can trade, and the
    Strategies tab says why.
  - The Mac's launchd job is removed.
- **The move.**
  1. Install the new binary on the Mac and set `host`.
  2. Prepare the server with its engine stopped.
  3. Stop the Mac's engine.
  4. Snapshot `engine.db` with `.backup`.
  5. Copy the ledger, the modes and the config to the server.
  6. Start the server's engine and watch it resume the open quotes.

  The quotes go unwatched for about 10 minutes.
- **Watching.** `ssh -t poly poly` opens the TUI on the server. Claude's
  checks run over SSH. `[tui] snapshots = false` keeps a TUI left open there
  from filling the 10 GB disk with market snapshots.

## Left to the builder

- The exact package list and logrotate settings, and how the scripts report
  progress.
- Whether `poly engine status` mentions `host`.

## Max's part

- Create the UpCloud account and the server (it needs his payment details),
  with the new SSH public key, and send the IP.
- Approve each of these when it comes up:
  - making the SSH key;
  - copying the key file to the server;
  - the moment of the switch.
