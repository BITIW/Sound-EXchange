# MP3 input fixture

`tone.mp3` is a synthetic 997 Hz sine, 44100 Hz, stereo, 80 ms, encoded with
FFmpeg 7.1.5 and libmp3lame at 128 kbit/s. It contains a test title tag.
No external recording is used. Generate with:

```sh
ffmpeg -f lavfi -i 'sine=frequency=997:sample_rate=44100:duration=0.08' \
  -ac 2 -c:a libmp3lame -b:a 128k -metadata title='SeX MP3 test' tone.mp3
```

Tests use the checked-in fixture and do not require an encoder. MP3 tests need
a libsndfile runtime with MPEG support; exact decoded values are compared with
the same installed decoder rather than pinned across decoder versions.
