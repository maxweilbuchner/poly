#!/usr/bin/env bash
# Sets up a fresh Ubuntu 24.04 or 26.04 server to run the strategy engine:
# Vienna time, security updates, key-only SSH behind a firewall, a `poly`
# user, and the engine's systemd user service (installed, not started). The
# program itself comes with scripts/deploy.sh. Safe to run again. Copy it over
# and run it as root, from the Mac:
#   scp scripts/server-setup.sh poly-root: && ssh poly-root bash server-setup.sh
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a
user=poly
home=/home/$user

step() { printf '\n── %s\n' "$1"; }

step "packages"
# A new server may still be installing its own first updates: wait for them.
lock_wait=-oDPkg::Lock::Timeout=600
apt-get update -q
apt-get upgrade -yq "$lock_wait" -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold
apt-get install -yq "$lock_wait" tzdata sqlite3 unattended-upgrades ufw logrotate curl ca-certificates chrony

step "time zone and clock"
timedatectl set-timezone Europe/Vienna
# Orders are signed with the time. UpCloud's trial firewall lets a time
# server's answer through only to port 123, so chrony asks from there.
echo "acquisitionport 123" >/etc/chrony/conf.d/10-poly.conf
systemctl restart chrony
chronyc waitsync 20 0.1 0 3 # no answer within a minute fails the setup

step "security updates"
cat >/etc/apt/apt.conf.d/20auto-upgrades <<'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
EOF

step "ssh: keys only"
# Read before the image's own files in sshd_config.d: the first value wins.
cat >/etc/ssh/sshd_config.d/10-poly.conf <<'EOF'
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
EOF
sshd -t
systemctl reload ssh || systemctl restart ssh
sshd -T | grep -E '^(passwordauthentication|kbdinteractiveauthentication|permitrootlogin) '

step "firewall: ssh only"
ufw allow OpenSSH >/dev/null
ufw --force enable >/dev/null
ufw status

step "user $user"
id "$user" >/dev/null 2>&1 || useradd --create-home --shell /bin/bash "$user"
usermod -p '*' "$user" # no password: it logs in with the key alone
install -d -m 700 -o "$user" -g "$user" "$home/.ssh"
install -m 600 -o "$user" -g "$user" /root/.ssh/authorized_keys "$home/.ssh/authorized_keys"
loginctl enable-linger "$user" # its services run without a login

step "engine service"
runuser -l "$user" -c 'install -d -m 700 ~/.local/bin ~/.config/poly ~/.local/share/poly ~/.config/systemd/user'
# On the PATH of `ssh poly poly …` too, which reads no profile.
ln -sfn "$home/.local/bin/poly" /usr/local/bin/poly
cat >"$home/.config/systemd/user/poly-engine.service" <<EOF
[Unit]
Description=poly strategy engine

[Service]
ExecStart=$home/.local/bin/poly engine run
Restart=always
RestartSec=60
StandardOutput=append:$home/poly-engine.log
StandardError=append:$home/poly-engine.log

[Install]
WantedBy=default.target
EOF
chown "$user:$user" "$home/.config/systemd/user/poly-engine.service"

step "log rotation"
cat >/etc/logrotate.d/poly-engine <<EOF
$home/poly-engine.log {
    su $user $user
    weekly
    rotate 8
    compress
    delaycompress
    copytruncate
    missingok
    notifempty
}
EOF
logrotate --debug /etc/logrotate.d/poly-engine 2>/dev/null

step "done"
echo "hostname: $(hostname)"
if [ -f /var/run/reboot-required ]; then echo "a reboot is pending (updates)"; fi
echo SETUP_OK
