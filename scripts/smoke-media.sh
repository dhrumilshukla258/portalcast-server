#!/bin/sh
# Runs inside the published image (docker.yml, smoke): the image's own ffprobe and ffmpeg read a small
# film in every usual container the way rust/crates/media/src/media_probe.rs lets them, over HTTP and with its list of
# formats ($1), and refuse a playlist; its ffmpeg scales a small picture as picture_sizes.rs has it do. The tests only have stand-ins for these programs.
set -eu
FORMATS=$1
D=$(mktemp -d); cd "$D"
printf '1\n00:00:00,200 --> 00:00:01,500\nHello there\n' > s.srt

make() { # <file> <video codec> <audio codec> [subtitle codec]
  subs=""; codec=""
  [ -n "${4:-}" ] && subs="-i s.srt" && codec="-c:s $4"
  # shellcheck disable=SC2086
  ffmpeg -nostdin -v error -y -f lavfi -i testsrc=d=2:s=128x96:r=10 -f lavfi -i sine=d=2 $subs -map 0 -map 1 ${subs:+-map 2} -c:v "$2" -c:a "$3" -strict -2 $codec "$1"
}
make a.mkv mpeg4 ac3 srt
make b.mkv mpeg4 ac3 ass
make a.mp4 mpeg4 aac mov_text
make a.mov mpeg4 aac mov_text
make a.avi mpeg4 ac3
make a.ts mpeg2video ac3
make a.flv flv aac
make a.wmv wmv2 wmav2
make a.webm libvpx libvorbis webvtt
printf '#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n' > list.m3u8

# With ranges, as the server's own loopback address answers.
cat > serve.js <<'JS'
const http = require("http"), fs = require("fs");
http.createServer((q, r) => {
  const file = "." + q.url, size = fs.statSync(file).size, m = /bytes=(\d+)-(\d*)/.exec(q.headers.range || "");
  const from = m ? Number(m[1]) : 0, to = m && m[2] ? Number(m[2]) : size - 1;
  if (from >= size) return r.writeHead(416).end();
  r.writeHead(m ? 206 : 200, { "Content-Length": to - from + 1, "Accept-Ranges": "bytes", ...(m ? { "Content-Range": `bytes ${from}-${to}/${size}` } : {}) });
  fs.createReadStream(file, { start: from, end: to }).pipe(r);
}).listen(38123, "127.0.0.1");
JS
node serve.js & SERVER=$!
trap 'kill $SERVER; rm -rf "$D"' EXIT
sleep 1

probe() { ffprobe -protocol_whitelist http,tcp -format_whitelist "$FORMATS" -probesize 5000000 -analyzeduration 2000000 -v quiet -print_format json -show_format -show_streams "http://127.0.0.1:38123/$1"; }
for f in a.mkv b.mkv a.mp4 a.mov a.avi a.ts a.flv a.wmv a.webm; do
  probe "$f" > out.json || { echo "$f: not read"; exit 1; }
  grep -q '"codec_type": "video"' out.json || { echo "$f: no video found"; exit 1; }
  echo "$f: read"
done
for f in a.mkv b.mkv a.mp4 a.mov a.webm; do
  ffmpeg -nostdin -v error -protocol_whitelist http,tcp -format_whitelist "$FORMATS" -i "http://127.0.0.1:38123/$f" -map 0:s:0 -f webvtt pipe:1 > out.vtt || { echo "$f: its subtitle was not read"; exit 1; }
  grep -q "Hello there" out.vtt || { echo "$f: its subtitle is missing"; exit 1; }
  echo "$f: subtitle read"
done
if probe list.m3u8 > out.json 2>/dev/null && grep -q codec_type out.json; then echo "a playlist was opened"; exit 1; fi
echo "a playlist is refused"

# My Library's pictures, with the words of rust/crates/media/src/picture_sizes.rs (a test there compares them).
scale() { ffmpeg -nostdin -v error -protocol_whitelist pipe -f "$1" -format_whitelist "$1" -i pipe:0 -vf "scale='min(342,iw)':-2" -q:v 4 -frames:v 1 -f image2pipe -c:v mjpeg pipe:1; }
picture() { # <file> <size> <its format> <the width it must have then>
  ffmpeg -nostdin -v error -y -f lavfi -i "testsrc=d=1:s=$2:r=1" -frames:v 1 "$1"
  scale "$3" < "$1" > scaled.jpg || { echo "$1: not scaled"; exit 1; }
  got=$(ffprobe -v error -show_entries stream=codec_name,width -of csv=p=0 scaled.jpg)
  [ "$got" = "mjpeg,$4" ] || { echo "$1: scaled to $got"; exit 1; }
  echo "$1: scaled"
}
picture p.jpg 600x900 jpeg_pipe 342
picture p.png 600x900 png_pipe 342
picture p.webp 600x900 webp_pipe 342
picture small.jpg 100x150 jpeg_pipe 100
nice -n 19 true || { echo "no nice for the pictures made ahead"; exit 1; }
