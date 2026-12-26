#!/usr/bin/env bash
# Makes the spoken prayer reminders in assets/voice/: one file for each prayer.
#
# Each file says the reminder, waits, greets with salam, says the reminder again and ends with
# "Khoda Hafez". The bot plays the file as it is, so to change the words or the voice, edit this
# script, run it, and build the bot again (the files are built into the program).
#
# Needs: uvx (from uv) and ffmpeg. The speech comes from Microsoft's online voices through the
# edge-tts tool, so this needs the internet. The bot itself does not.
#
# To use your own recording instead, put a file with the same name in assets/voice/ and rebuild.
set -euo pipefail

VOICE="${VOICE:-bn-BD-PradeepNeural}"
OUT="$(cd "$(dirname "$0")/.." && pwd)/assets/voice"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"

say() { # say <name> <text>
    uvx edge-tts --voice "$VOICE" --text "$2" --write-media "$WORK/$1.mp3" >/dev/null 2>&1
}

say salam "আসসালামু আলাইকুম।"
say bye "খোদা হাফেজ।"
say fajr "ফজরের নামাজের সময় হয়েছে। নামাজ আগে।"
say dhuhr "যোহরের নামাজের সময় হয়েছে। নামাজ আগে।"
say asr "আসরের নামাজের সময় হয়েছে। নামাজ আগে।"
say maghrib "মাগরিবের নামাজের সময় হয়েছে। নামাজ আগে।"
say isha "এশার নামাজের সময় হয়েছে। নামাজ আগে।"
say jummah "জুমার নামাজের সময় হয়েছে। নামাজ আগে।"

for prayer in fajr dhuhr asr maghrib isha jummah; do
    # Quiet first, so the first word is not lost while the voice connection settles. Then:
    # reminder, a pause, salam, the reminder again, Khoda Hafez.
    ffmpeg -nostdin -hide_banner -loglevel error -y \
        -i "$WORK/$prayer.mp3" -i "$WORK/salam.mp3" -i "$WORK/$prayer.mp3" -i "$WORK/bye.mp3" \
        -filter_complex "
            [0:a]aresample=48000,adelay=800:all=1,apad=pad_dur=1.6[a];
            [1:a]aresample=48000,apad=pad_dur=0.7[b];
            [2:a]aresample=48000,apad=pad_dur=0.7[c];
            [3:a]aresample=48000,apad=pad_dur=0.4[d];
            [a][b][c][d]concat=n=4:v=0:a=1,loudnorm=I=-16:TP=-1.5:LRA=11[out]" \
        -map "[out]" -ac 1 -ar 48000 -c:a libopus -b:a 48k "$OUT/$prayer.ogg"
    echo "made $OUT/$prayer.ogg"
done
