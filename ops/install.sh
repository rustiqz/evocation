#!/usr/bin/env bash
# Install the hunt farm on a droplet (design section 22). Run once, from a
# copy of ops/, with sudo:  sudo ./install.sh
#
# Safe to rerun: it updates the scripts and units and keeps the state, the
# deploy key and the counts. It never starts the timer; ops/README.md says how.
#
# What it does:
#   - installs curl, git, jq and the SSH client, and makes sure security
#     updates install themselves (unattended-upgrades);
#   - creates the system user `farm` (no login shell, no sudo) and its state
#     directory /var/lib/evocation-farm;
#   - generates the deploy key on this machine (the private key never leaves
#     it) and pins github.com's SSH host keys from https://api.github.com/meta;
#   - installs farm.sh (owned by root, so the farm cannot change its own code)
#     and the systemd service and timer;
#   - prints the public key and the next steps.
set -euo pipefail

if [[ $(id -u) -ne 0 ]]; then
  echo "install.sh: run with sudo" >&2
  exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
root=/var/lib/evocation-farm
lib=/usr/local/lib/evocation-farm
units=/etc/systemd/system

echo "== packages"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -q --no-install-recommends ca-certificates curl git jq openssh-client \
  util-linux unattended-upgrades

echo "== user and directories"
if ! id farm >/dev/null 2>&1; then
  useradd --system --home-dir "$root" --shell /usr/sbin/nologin farm
fi
install -d -o farm -g farm -m 750 "$root"
for dir in bin cursors finds data tmp; do
  install -d -o farm -g farm -m 750 "$root/$dir"
done
install -d -o farm -g farm -m 700 "$root/ssh"

echo "== deploy key"
if [[ ! -f $root/ssh/deploy_key ]]; then
  # As farm, so only farm can read the private key.
  runuser -u farm -- ssh-keygen -q -t ed25519 -N "" \
    -C "evocation-farm@$(hostname)" -f "$root/ssh/deploy_key"
fi

echo "== github.com host keys"
keys=$(curl -fsSL --max-time 30 https://api.github.com/meta | jq -r '.ssh_keys[] | "github.com " + .')
if [[ -z $keys ]]; then
  echo "install.sh: could not read GitHub's SSH host keys" >&2
  exit 1
fi
printf '%s\n' "$keys" | install -o farm -g farm -m 644 /dev/stdin "$root/ssh/known_hosts"

echo "== scripts and units"
install -d -o root -g root -m 755 "$lib"
install -o root -g root -m 755 "$here/farm.sh" "$lib/farm.sh"
install -o root -g root -m 644 "$here/evocation-farm.service" "$units/evocation-farm.service"
install -o root -g root -m 644 "$here/evocation-farm.timer" "$units/evocation-farm.timer"
systemctl daemon-reload

echo "== checks"
# The farm listens on nothing; SSH should be the only open port (R8.2).
if command -v sshd >/dev/null && sshd -T 2>/dev/null | grep -qi '^passwordauthentication yes'; then
  echo "WARNING: SSH allows password logins; set PasswordAuthentication no"
fi
echo "Listening TCP ports (expect only SSH):"
ss -tlnH | awk '{print "  " $4}'

cat <<EOF

Installed. Next steps (see ops/README.md):

1. Add this public key as a deploy key WITH WRITE ACCESS on
   https://github.com/rustiqz/evocation-data/settings/keys/new

   $(cat "$root/ssh/deploy_key.pub")

2. Run one tick by hand and read its log:
   sudo systemctl start evocation-farm.service
   journalctl -u evocation-farm.service -n 50 --no-pager

3. Start the timer (every 10 minutes, and 2 minutes after boot):
   sudo systemctl enable --now evocation-farm.timer
EOF
