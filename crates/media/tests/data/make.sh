#!/bin/bash
# Makes the files in this directory from the signal in ../common/mod.rs. They are committed, because
# the encoders aren't there everywhere the tests run. Made with ffmpeg 5.1 (LAME, its own AAC) and
# fdkaac 1.0 (Debian 12: main and contrib). From the repo root: bash crates/media/tests/data/make.sh
set -e
out=$(dirname "$(readlink -f "$0")")
w=$(mktemp -d)
trap 'rm -rf "$w"' EXIT
cargo run -q -p tapehand-media --example make_test_wavs -- "$w"
s=$w/stereo48.wav m=$w/mono441.wav
cd "$w"

ffmpeg -v error -y -i "$s" stereo48.flac
ffmpeg -v error -y -i "$m" -sample_fmt s32 -bits_per_raw_sample 24 mono441-24bit.flac

ffmpeg -v error -y -i "$s" -b:a 160k -write_id3v1 1 -metadata title=sweep stereo48.mp3   # LAME tag, ID3v2 and ID3v1
ffmpeg -v error -y -i "$m" -q:a 2 mono441.mp3                                            # variable bit rate
ffmpeg -v error -y -i "$s" -b:a 160k -write_xing 0 -id3v2_version 0 untagged.mp3         # says nothing about its delay

ffmpeg -v error -y -i "$s" -c:a aac -b:a 128k stereo48.m4a                               # edit list
ffmpeg -v error -y -i "$m" -c:a aac -b:a 96k mono441.m4a
fdkaac -S -p 2 -b 128k --gapless-mode 0 -o itunes.m4a "$s"                               # iTunSMPB, no edit list
ffmpeg -v error -y -i "$s" -c:a aac -b:a 128k -movflags frag_keyframe+empty_moov fragmented.m4a
ffmpeg -v error -y -i "$s" -c:a aac -b:a 128k stream.aac                                 # ADTS
# a video whose audio starts 0.1 s in
ffmpeg -v error -y -f lavfi -i testsrc=s=32x32:r=10:d=1.2 -itsoffset 0.1 -i "$s" -map 0:v -map 1:a -c:v mpeg4 -c:a aac -b:a 128k video.mp4

# refused
fdkaac -S -p 5 -b 48k -o he.m4a "$s"          # HE-AAC, said after the LC configuration
fdkaac -S -p 5 -b 48k -f 2 -o he.aac "$s"     # HE-AAC, said nowhere
ffmpeg -v error -y -i "$s" -ac 6 -c:a aac -b:a 64k surround.m4a
ffmpeg -v error -y -i "$m" -c:a alac alac.m4a

rm "$s" "$m"
cp ./* "$out/"
