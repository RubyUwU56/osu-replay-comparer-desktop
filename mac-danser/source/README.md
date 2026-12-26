# danser for macOS

danser-go 0.12.1 by Wieku (GPL-3.0, https://github.com/Wieku/danser-go), changed on 2026-12-24 to run on macOS.
`danser-go-0.12.1-original.tar.gz` is the untouched source, `macos.patch` holds all changes.

What changed: OpenGL 4.2 to 4.6 functions are rebuilt on OpenGL 4.1 (`macgl/v3.3-core/gl/macos.go`),
recording uses a hidden window, `DANSER_DATA_DIR` moves writable files out of the app, and the first
recording already follows `-sPatch`. The launcher window is not adapted or tested.

## Build

Needs Go 1.27 and Apple's command line tools. The result needs macOS 13, because of Go.

    tar xzf danser-go-0.12.1-original.tar.gz && cd danser-go-0.12.1
    patch -E -p1 < ../macos.patch
    mkdir maclib   # libbass, libbass_fx, libbassmix, libyuv, libSDL3 (.dylib, both architectures)
    sh build-macos.sh arm64 out-arm64
    sh build-macos.sh x86_64 out-x86_64
    go run tools/assets/assets.go ./ out-arm64/   # assets.dpak, the same for both

Libraries: BASS, BASS_FX and BASSmix 2.4 (un4seen.com, free for non-commercial use only), SDL 3.4.22 (libsdl.org),
libyuv (chromium.googlesource.com/libyuv/libyuv, built with clang++ from `source/*.cc`).

ffmpeg 7.1.1 (ffmpeg.org, LGPL-2.1), unchanged, built once per architecture with:

    ./configure --cc="clang -arch arm64" --enable-cross-compile --target-os=darwin --arch=arm64 \
      --disable-autodetect --enable-videotoolbox --enable-audiotoolbox --enable-zlib --disable-doc \
      --disable-ffplay --disable-debug --disable-network
    # x86_64: also --disable-x86asm
