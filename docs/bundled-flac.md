# Bundled FLAC with true PCM32

The CLI now reads and writes FLAC through `sexio-flac`, using `libflac-sys
0.3.4` with only `build-flac` enabled. It statically compiles its bundled
libFLAC 1.5.0; Ogg and system-library linking are disabled. CMake and a C
compiler are build-time requirements. No system codec library or helper
executable is required at runtime for FLAC input/output.

libFLAC added 32-bit encoding/decoding in version 1.4.0:
https://xiph.org/flac/2022/09/09/flac-1-4-0-released.html
Bundled dependency source and license:
https://github.com/mgeier/libflac-sys

FLAC defaults to 32-bit PCM, as do WAVE and AIFF. Explicit `--bits 8`, `16`,
`24` and `32` remain supported. The codec handles 4..32 bits and 1..8 channels.
This changes the FLAC encoder/backend and therefore previously produced FLAC
container bytes; the signal arithmetic is unchanged. Older players without
FLAC32 support may need `--bits 24`.

Input arrives as exact signed integers shifted to Q1.63. Output passes the
actual signed PCM codes to libFLAC, including the lowest eight bits at PCM32.
Compression level 5, one encoder thread, fixed 4096-frame blocks and encoder
verification are used. Output buffers hold one codec block; neither direction
loads the whole file. Reader errors, frame corruption, truncated known-duration
streams and audio MD5 mismatches fail without publishing an output file.

Vorbis comments map to the existing ten typed metadata fields, preserving
UTF-8 values. Unknown tags, pictures and seek tables are not copied, consistent
with the existing typed metadata scope. Decoder and encoder are behind safe
Rust APIs; synchronous C callbacks use stable boxed contexts and Rust file I/O,
so paths do not need conversion to narrow C filenames.

Tests exercise empty and one-frame files, 4/8/16/24/32-bit widths, full signed
endpoints, low bits, mono/stereo/eight-channel PCM, Unicode metadata, arbitrary
chunk boundaries, byte-identical encoding, CRC/truncation and MD5 rejection.
CLI regression covers the original FLAC-to-8-kHz command with PCM32 output.

Executed independent check: the deterministic `repro_fixtures` eight-channel
PCM32 WAVE (97 frames, including endpoints and low bits) was encoded by SeX,
accepted by `flac -t`, and decoded by FFmpeg to signed little-endian PCM32.
The original WAVE, independently decoded FLAC, and SeX FLAC-to-WAVE round trip
all produced PCM SHA-256
`2ead67511cfa3bd7d656679b33ae1c20f374148e7eaec7616565c7cd9df1eaa5`.
The built Linux executable's dynamic dependency list contains only libc,
libm, libgcc_s and the platform loader, with no codec shared libraries.
