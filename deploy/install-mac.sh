#!/bin/zsh
# Builds Zwifty (the Discord bot) on this Mac and runs it as a background service that starts at login and
# restarts by itself. Run it on the Mac, from anywhere:  ./deploy/install-mac.sh
# Safe to run again after every update.
set -euo pipefail

cd "$(dirname "$0")/.."
PROJECT="$PWD"
LABEL="com.zwifty.bot"
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
SERVICE_PATH="/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin:$HOME/.deno/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export PATH="$SERVICE_PATH"

# program-to-find : Homebrew package that provides it
missing=()
for pair in cargo:rust ffmpeg:ffmpeg yt-dlp:yt-dlp deno:deno cmake:cmake pkg-config:pkgconf; do
    command -v "${pair%%:*}" >/dev/null || missing+=("${pair##*:}")
done
if (( ${#missing} )); then
    if command -v brew >/dev/null; then
        echo "Installing: ${missing[*]}"
        brew install "${missing[@]}"
    else
        echo "Missing: ${missing[*]}. Install Homebrew from https://brew.sh, then run this again." >&2
        exit 1
    fi
fi

if [[ ! -f .env ]]; then
    echo "There is no .env here. Copy .env.example to .env and put the bot token in it." >&2
    exit 1
fi
chmod 600 .env

echo "Building (the first build takes a few minutes)..."
cargo build --release
mkdir -p data logs "$HOME/Library/LaunchAgents"

# caffeinate keeps the Mac awake for as long as the bot runs.
cat > "$PLIST" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$LABEL</string>
    <key>ProgramArguments</key>
    <array>
        <string>/usr/bin/caffeinate</string>
        <string>-is</string>
        <string>$PROJECT/target/release/zwifty-bot</string>
    </array>
    <key>WorkingDirectory</key>
    <string>$PROJECT</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>$SERVICE_PATH</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>15</integer>
    <key>StandardOutPath</key>
    <string>$PROJECT/logs/bot.log</string>
    <key>StandardErrorPath</key>
    <string>$PROJECT/logs/bot.log</string>
</dict>
</plist>
PLIST

DOMAIN="gui/$(id -u)"
launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
# bootout returns before the old service is gone, and bootstrap fails until it is.
for _ in {1..40}; do
    launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1 || break
    sleep 0.5
done
launchctl bootstrap "$DOMAIN" "$PLIST"
launchctl kickstart -k "$DOMAIN/$LABEL"

sleep 6
echo
echo "Last lines of $PROJECT/logs/bot.log:"
tail -n 12 logs/bot.log || true
echo
echo "Service: $LABEL.  Stop it:  launchctl bootout $DOMAIN/$LABEL"
