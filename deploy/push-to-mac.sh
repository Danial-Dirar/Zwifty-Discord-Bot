#!/bin/sh
# Copies this project to the Mac over SSH, then builds and (re)starts the bot there.
# Run it on this computer, from the project folder:
#     ./deploy/push-to-mac.sh            # uses the SSH host "mac" and the folder ~/zwifty-bot
#     ./deploy/push-to-mac.sh host dir   # another host or folder
# The copy includes .env (the tokens). The Mac's own data/ and logs/ are left alone.
set -eu

HOST="${1:-mac}"
DEST="${2:-zwifty-bot}"
cd "$(dirname "$0")/.."

if [ ! -f .env ]; then
    echo "There is no .env here. Copy .env.example to .env and put the bot token in it." >&2
    exit 1
fi

rsync -az --delete \
    --exclude /target --exclude /data --exclude /logs --exclude /.git \
    ./ "$HOST:$DEST/"

ssh "$HOST" "cd '$DEST' && ./deploy/install-mac.sh"
