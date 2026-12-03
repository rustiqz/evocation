# Hunt farm

A droplet that hunts every app and variant in swarm mode, around the clock,
at the lowest CPU priority, and publishes what it finds as `farm.json` to
[rustiqz/evocation-data](https://github.com/rustiqz/evocation-data). The
design is in `.kiro/specs/evocation/design.md`, section 22.

- `farm.sh` runs one tick:
  1. It exits at once if a pause file exists.
  2. It installs a new binary if CI published one, and the counts start afresh.
  3. It hunts 500-seed chunks for up to 8 minutes, giving each chunk to the
     app and variant that has searched the fewest seeds.
  4. It pushes `farm.json`.
- `evocation-farm.timer` starts a tick every 10 minutes, and 2 minutes after
  boot. `evocation-farm.service` runs it as the user `farm` with `Nice=19`, idle
  CPU and IO scheduling, at most 300 MB of memory, and write access to
  `/var/lib/evocation-farm` only. It is also sandboxed (see Hardening below).
- `install.sh` sets it all up. It is safe to rerun.

The binary comes from the `farm-latest` prerelease. CI rebuilds it on every
push to `main` once the checks pass. The droplet downloads it without a token
and verifies its checksum. Nothing is compiled on the droplet, and the farm
listens on no port.

## Deploy

You need an Ubuntu 24.04 droplet, or anything with at least its glibc (the
binary is built on `ubuntu-24.04`), and a user with sudo. Do this only once
https://github.com/rustiqz/evocation/releases/tag/farm-latest exists: the
first push to `main` after this lands creates it.

1. **Copy `ops/` to the droplet and install**:

   ```sh
   scp -r ops evocation-sfo2-01:evocation-ops
   ssh evocation-sfo2-01 'sudo ~/evocation-ops/install.sh'
   ```

   It installs `curl`, `git`, `jq` and `unattended-upgrades`, and creates the
   user `farm`. It
   generates the deploy key on the droplet, so the private key never leaves
   it. It installs the units but does not start them. At the end it prints
   the public key, warns if SSH accepts passwords, and lists the listening
   ports, which should be SSH only.

2. **Add the deploy key**: on
   https://github.com/rustiqz/evocation-data/settings/keys/new paste the
   printed `ssh-ed25519 ...` line, name it `evocation-farm`, and tick **Allow
   write access**. The key can write to that repository and nothing else.

3. **Run one tick by hand** and watch it:

   ```sh
   sudo systemctl start --no-block evocation-farm.service
   journalctl -u evocation-farm.service -f
   ```

   The tick ends within about 9 minutes with `farm: published farm.json`.
   Check https://github.com/rustiqz/evocation-data/blob/main/farm.json.

4. **Start the timer**:

   ```sh
   sudo systemctl enable --now evocation-farm.timer
   systemctl list-timers evocation-farm.timer
   ```

Optionally, close every port but SSH with
`sudo ufw allow OpenSSH && sudo ufw enable`.

## Pause and resume

A real-cluster run (M9) needs the machine to itself (R8.4):

```sh
sudo touch /var/lib/evocation-farm/pause
systemctl is-active evocation-farm.service   # wait until this says "inactive"
```

A tick that is already running stops before its next chunk. While the pause
file exists, every tick exits at once and changes nothing. To resume:

```sh
sudo rm /var/lib/evocation-farm/pause
```

## Real-cluster runs with network faults

`evocation real` (design 23) needs no root for pauses and crashes. Its
`partition` and `netem` faults run iptables and tc commands on the loopback
interface, each through `sudo -n`, and `real-sudoers` allows exactly those
commands. The driver itself refuses to run as root. To allow them for one
user on the droplet (Ubuntu 24.04; sudo 1.9.10 or later reads the file's
regular expressions):

```sh
sudo groupadd --system evocation-real
sudo usermod -aG evocation-real "$USER"     # then log in again
sudo install -m 0440 -o root -g root ~/evocation-ops/real-sudoers /etc/sudoers.d/evocation-real
sudo visudo -c
sudo -n -l /usr/sbin/tc qdisc del dev lo root   # prints the command if allowed
```

Never add the user `farm`: the farm needs no root. Pause the farm first (see
above), then for example:

```sh
evocation real --app raft-kv --duration 60 --nemesis all --out record.json
EVOCATION_REAL_ROOT=1 cargo test -p evocation-cli --test real   # from a checkout
```

What the commands can do: create, flush and delete the iptables chain
`EVOCATION`, jump to it from `INPUT` for `lo`, and add DROP rules for single
TCP ports to it; put a `prio` qdisc with a `netem` band on `lo`, filter ports
into it, and remove both. So the group can block or slow loopback ports, and
nothing else. A run removes its rules when it ends, on an error and on
Ctrl-C. A run killed with SIGKILL leaves them, and the next run clears them.
To clear them by hand:

```sh
sudo iptables -w -F EVOCATION
sudo tc qdisc del dev lo root
```

Without the entry, a run with `partition` or `netem` stops before it starts
and names this file. `check.sh` checks the file's syntax with `visudo -c`.
`real-sudoers.test.mjs` runs the driver with a fake sudo that logs every
command, and checks that each command matches one of the file's rules.

## Logs and state

```sh
journalctl -u evocation-farm.service -n 100 --no-pager   # recent ticks
journalctl -u evocation-farm.service -f                  # follow
systemctl status evocation-farm.timer                    # next and last run
```

Each chunk logs one line, `farm: raft-kv (amnesia) seeds 0..500: 27
failures`. A failed push or download is logged and retried on the next tick.

Corrupt state heals itself. A finds file or cursor that cannot be read is
logged as an error and moved aside to `finds/<app>-<variant>.json.corrupt`,
and that app and variant starts again from seed 0.

The state lives in `/var/lib/evocation-farm/`:

| Path | What it holds |
|---|---|
| `bin/` | The binary, its checksum, its build (commit SHA) and when it was installed |
| `cursors/<app>-<variant>` | The next seed to hunt |
| `finds/<app>-<variant>.json` | Failure totals and the last 20 finds |
| `data/` | `farm.json`, in a git repository that keeps a single commit |
| `ssh/` | The deploy key and GitHub's pinned SSH host keys |

## Hardening

Beyond the user and the read-only file system, the service has:
- no capabilities, and no set-user-ID programs;
- no devices, kernel tunables, kernel modules, kernel logs or clock;
- no other users' processes;
- only IPv4, IPv6 and Unix sockets, and no new namespaces;
- no writable and executable memory;
- a system call filter (`@system-service` minus `@privileged` and
  `@resources`; blocked calls fail with `EPERM`);
- `UMask=0077`, so the files it creates are readable by `farm` only.

The full list, with the reason for each group, is in
`evocation-farm.service`. To score it on the droplet:

```sh
systemd-analyze security evocation-farm.service
```

Before these options it scored 8.3 EXPOSED. With them
`systemd-analyze security --offline=true` scores the file 1.2 OK. `check.sh`
fails if the score goes above 3.

## Updates

- **New binary**: automatic. Each tick compares the release checksum. A new
  build starts the counts afresh, because seeds found by an older build may
  not fail the same way in the site's build.
- **New scripts or units**, such as the hardened service: copy `ops/` again
  and rerun the installer. It keeps the key, the state and the timer's state,
  and the next tick runs under the new unit:

  ```sh
  ssh evocation-sfo2-01 'rm -r ~/evocation-ops'   # else scp nests a second ops/ inside
  scp -r ops evocation-sfo2-01:evocation-ops
  ssh evocation-sfo2-01 'sudo ~/evocation-ops/install.sh'
  ssh evocation-sfo2-01 'systemd-analyze security evocation-farm.service | tail -n 1'
  ```

## Running it locally

`check.sh` runs `ops/farm.test.mjs`, which drives `farm.sh` against a scratch
directory. To run a tick by hand:

```sh
cargo build --release -p evocation-cli
FARM_ROOT=/tmp/farm FARM_BIN=target/release/evocation FARM_NO_PUSH=1 \
  FARM_BUDGET_SECONDS=10 ops/farm.sh
jq . /tmp/farm/data/farm.json
```

- `FARM_CHUNK` sets the seeds per chunk.
- `FARM_MAX_CHUNKS` stops a tick after that many chunks. Unset means no
  limit, as in production. The tests use it so each tick does an exact
  amount of work.
- `FARM_DATA_REPO` pushes somewhere other than the data repository, for
  example a local bare repository.
