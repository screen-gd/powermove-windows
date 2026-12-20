#!/usr/bin/env bash
# Builds Powermove's FFmpeg from pinned sources for Windows x64: the Windows
# counterpart of build.sh, from the same sources.lock and configure flags.
#
#   powershell engine/third_party/ffmpeg/build-windows.ps1   # sets up MSVC + MSYS2, then runs this
#
# Runs in MSYS2's UCRT64 shell with MinGW-w64 GCC. FFmpeg links every pinned
# dependency statically into its DLLs, and with MSVC's lib.exe on PATH it also
# writes MSVC import libraries (avcodec.lib, ...) that Rust's MSVC target links.
# LGPL components only, as on macOS: no --enable-gpl, no --enable-nonfree, no
# x264 or x265. ProRes export has no VideoToolbox here, so FFmpeg's LGPL prores_ks
# encoder is enabled (the other two FFmpeg ProRes encoders stay out).
#
# Windows differences from build.sh: Media Foundation (h264_mf/hevc_mf encoders,
# the counterpart of VideoToolbox encode; patches/windows adds HEVC Main10 from P010),
# D3D11VA and DXVA2 (hardware decode), Win32 threads instead of pthreads, and
# iconv/bzlib from MSYS2's static packages (macOS links its system copies).
#
# Output, default $PM_FFMPEG_DIR or <here>/out-windows:
#   bin/       av*.dll, sw*.dll, ffmpeg.exe, ffprobe.exe
#   lib/       MSVC import libraries (avcodec.lib, ...)
#   include/   headers (for bindgen)
#   share/licenses/<component>/   license texts for every shipped component
#
# Environment overrides: PM_FFMPEG_OUT, PM_FFMPEG_WORK, PM_FFMPEG_DOWNLOADS, PM_FFMPEG_JOBS.
#   PM_FFMPEG_RESUME=1   keep a finished dependency prefix and only rebuild FFmpeg
#   PM_FFMPEG_ASSEMBLE_ONLY=1   with RESUME, only assemble the output from the last FFmpeg build
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CACHE="$(cygpath -u "${PM_ENGINE_CACHE:-$LOCALAPPDATA/powermove-engine}")"
OUT="${PM_FFMPEG_OUT:-${PM_FFMPEG_DIR:+$(cygpath -u "$PM_FFMPEG_DIR")}}"
OUT="${OUT:-$CACHE/ffmpeg/out}"
WORK="${PM_FFMPEG_WORK:-$CACHE/ffmpeg/work}"
DOWNLOADS="${PM_FFMPEG_DOWNLOADS:-$CACHE/ffmpeg/downloads}"
LOCK="$HERE/sources.lock"
FAKE_PREFIX="/powermove/ffmpeg"

log() { printf '\n==> %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[[ "${MSYSTEM:-}" == UCRT64 ]] || die "run from MSYS2's UCRT64 environment (build-windows.ps1 does this)"
for tool in gcc g++ make cmake ninja pkg-config python3 curl sha256sum tar xz autoconf automake libtoolize nasm patch lib.exe; do
  command -v "$tool" >/dev/null 2>&1 || die "missing build tool: $tool"
done
PYTHON="$(command -v python3)"
JOBS="${PM_FFMPEG_JOBS:-$(( $(nproc) - 2 ))}"
(( JOBS >= 1 )) || JOBS=1

unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS LIBS CPATH C_INCLUDE_PATH CPLUS_INCLUDE_PATH LIBRARY_PATH \
  PKG_CONFIG_PATH CMAKE_PREFIX_PATH MAKEFLAGS
export LC_ALL=C TZ=UTC
# GCC, not the MSVC cl.exe the launcher also puts on PATH (for lib.exe).
export CC=gcc CXX=g++

PREFIX="$WORK/prefix"
SRC="$WORK/src"
STAGE="$WORK/stage"
export PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
BASE_FLAGS="-O2 -ffile-prefix-map=$WORK=/pm-ffmpeg"

# ── Sources (as build.sh) ──────────────────────────────────────────────────────

NAMES=(); VERSIONS=(); SHAS=(); DIRS=(); LICENSES=(); LICENSE_FILES=(); URLS=()
while read -r name version sha dir license license_files url rest; do
  [[ -z "$name" || "$name" == \#* ]] && continue
  [[ -n "$url" && -z "$rest" ]] || die "malformed line in sources.lock for $name"
  [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "bad sha256 for $name in sources.lock"
  NAMES+=("$name"); VERSIONS+=("$version"); SHAS+=("$sha"); DIRS+=("$dir")
  LICENSES+=("$license"); LICENSE_FILES+=("$license_files"); URLS+=("$url")
done < <(tr -d '\r' < "$LOCK")

idx() {
  local i
  for i in "${!NAMES[@]}"; do [[ "${NAMES[$i]}" == "$1" ]] && { echo "$i"; return 0; }; done
  die "unknown source: $1"
}
version_of() { echo "${VERSIONS[$(idx "$1")]}"; }
src_of() { echo "$SRC/${DIRS[$(idx "$1")]}"; }
archive_path() { local i; i="$(idx "$1")"; printf '%s/%s-%s' "$DOWNLOADS" "$1" "${URLS[$i]##*/}"; }
sha_of_file() { sha256sum "$1" | cut -d' ' -f1; }

fetch() {
  local name="$1" i file actual
  i="$(idx "$name")"; file="$(archive_path "$name")"
  [[ -f "$file" && "$(sha_of_file "$file")" == "${SHAS[$i]}" ]] && return 0
  log "fetch $name ${VERSIONS[$i]}"
  mkdir -p "$DOWNLOADS"
  rm -f "$file" "$file.partial"
  curl -fsSL --retry 3 --connect-timeout 30 --proto '=https' --tlsv1.2 -o "$file.partial" "${URLS[$i]}" \
    || die "download failed: ${URLS[$i]}"
  actual="$(sha_of_file "$file.partial")"
  [[ "$actual" == "${SHAS[$i]}" ]] || { rm -f "$file.partial"; die "checksum mismatch for $name: expected ${SHAS[$i]}, got $actual"; }
  mv "$file.partial" "$file"
}

extract() {
  local name="$1" i file
  i="$(idx "$name")"; file="$(archive_path "$name")"
  [[ "$(sha_of_file "$file")" == "${SHAS[$i]}" ]] || die "cached archive for $name changed; delete $file"
  rm -rf "${SRC:?}/${DIRS[$i]}"
  # Archives carry symlinks MSYS2 cannot always make; copies are equivalent here.
  MSYS=winsymlinks:lnk tar -xf "$file" -C "$SRC" --no-same-owner
  [[ -d "$SRC/${DIRS[$i]}" ]] || die "archive for $name did not contain ${DIRS[$i]}/"
}

RESUME=
[[ "${PM_FFMPEG_RESUME:-0}" == 1 && -f "$PREFIX/lib/libzimg.a" ]] && RESUME=1
log "workspace $WORK${RESUME:+ (resuming)}"
if [[ -z "$RESUME" ]]; then
  rm -rf "$WORK"
  mkdir -p "$PREFIX/lib/pkgconfig" "$SRC" "$STAGE"
  for name in "${NAMES[@]}"; do fetch "$name"; extract "$name"; done
elif [[ "${PM_FFMPEG_ASSEMBLE_ONLY:-0}" != 1 ]]; then
  rm -rf "$STAGE" && mkdir -p "$STAGE"
  fetch ffmpeg && extract ffmpeg
fi

MESON=("$PYTHON" -I "$(src_of meson)/meson.py")
MESON_COMMON=(--prefix="$PREFIX" --libdir=lib --buildtype=release --default-library=static
  --wrap-mode=nofallback --auto-features=disabled -Db_ndebug=true)
CMAKE_COMMON=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$PREFIX" -DCMAKE_INSTALL_LIBDIR=lib
  -DCMAKE_PREFIX_PATH="$PREFIX" -DBUILD_SHARED_LIBS=OFF -DCMAKE_C_COMPILER=gcc -DCMAKE_CXX_COMPILER=g++)
with_flags() { CFLAGS="$BASE_FLAGS" CXXFLAGS="$BASE_FLAGS" "$@"; }

# ── Static dependencies ───────────────────────────────────────────────────────

build_zlib() {
  log "build zlib"
  cd "$(src_of zlib)"
  with_flags make -f win32/Makefile.gcc -j"$JOBS" libz.a
  make -f win32/Makefile.gcc install BINARY_PATH="$PREFIX/bin" INCLUDE_PATH="$PREFIX/include" LIBRARY_PATH="$PREFIX/lib"
  printf 'prefix=%s\nlibdir=${prefix}/lib\nincludedir=${prefix}/include\nName: zlib\nDescription: zlib\nVersion: %s\nLibs: -L${libdir} -lz\nCflags: -I${includedir}\n' \
    "$PREFIX" "$(version_of zlib)" > "$PREFIX/lib/pkgconfig/zlib.pc"
}

build_libvpx() {
  log "build libvpx"
  mkdir -p "$WORK/build/libvpx" && cd "$WORK/build/libvpx"
  CFLAGS="$BASE_FLAGS" CXXFLAGS="$BASE_FLAGS" \
    "$(src_of libvpx)/configure" --target=x86_64-win64-gcc \
    --enable-static --disable-shared --enable-pic --enable-vp8 --enable-vp9 --enable-vp9-highbitdepth \
    --enable-runtime-cpu-detect --disable-examples --disable-tools --disable-docs --disable-unit-tests \
    --disable-debug --disable-install-bins --disable-install-srcs
  make -j"$JOBS" PREFIX="$PREFIX"
  make install PREFIX="$PREFIX" DIST_DIR="$PREFIX"
}

build_opus() {
  log "build opus"
  cd "$(src_of opus)"
  with_flags ./configure --host=x86_64-w64-mingw32 --prefix="$PREFIX" --libdir="$PREFIX/lib" --enable-static --disable-shared --with-pic \
    --disable-doc --disable-extra-programs
  make -j"$JOBS"
  make install
}

build_dav1d() {
  log "build dav1d"
  CFLAGS="$BASE_FLAGS" "${MESON[@]}" setup "$WORK/build/dav1d" "$(src_of dav1d)" "${MESON_COMMON[@]}" \
    -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false -Denable_asm=true
  "${MESON[@]}" install -C "$WORK/build/dav1d"
}

build_svtav1() {
  log "build SVT-AV1"
  CFLAGS="$BASE_FLAGS" CXXFLAGS="$BASE_FLAGS" cmake -S "$(src_of svt-av1)" -B "$WORK/build/svt-av1" "${CMAKE_COMMON[@]}" \
    -DBUILD_APPS=OFF -DBUILD_TESTING=OFF -DSVT_AV1_LTO=OFF -DREPRODUCIBLE_BUILDS=ON -DEXCLUDE_HASH=ON
  cmake --build "$WORK/build/svt-av1" -j "$JOBS"
  cmake --install "$WORK/build/svt-av1"
}

build_freetype() {
  log "build freetype"
  CFLAGS="$BASE_FLAGS" "${MESON[@]}" setup "$WORK/build/freetype" "$(src_of freetype)" "${MESON_COMMON[@]}" \
    -Dzlib=system -Dpng=disabled -Dbzip2=disabled -Dbrotli=disabled -Dharfbuzz=disabled -Dtests=disabled -Dmmap=enabled
  "${MESON[@]}" install -C "$WORK/build/freetype"
}

build_harfbuzz() {
  log "build harfbuzz"
  CFLAGS="$BASE_FLAGS" CXXFLAGS="$BASE_FLAGS" "${MESON[@]}" setup "$WORK/build/harfbuzz" "$(src_of harfbuzz)" "${MESON_COMMON[@]}" \
    -Dfreetype=enabled -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dchafa=disabled -Dicu=disabled \
    -Dgraphite=disabled -Dgraphite2=disabled -Dcoretext=disabled -Ddirectwrite=disabled -Dgdi=disabled \
    -Draster=disabled -Dvector=disabled -Dsubset=disabled -Dtests=disabled -Dintrospection=disabled \
    -Ddocs=disabled -Dutilities=disabled -Dbenchmark=disabled
  "${MESON[@]}" install -C "$WORK/build/harfbuzz"
}

build_zimg() {
  log "build zimg"
  cd "$(src_of zimg)"
  ./autogen.sh >/dev/null
  MKDIR_P="mkdir -p" with_flags ./configure --host=x86_64-w64-mingw32 --prefix="$PREFIX" --libdir="$PREFIX/lib" --enable-static --disable-shared --with-pic \
    --disable-testapp --disable-example --disable-unit-test
  make -j"$JOBS"
  make install
}

if [[ -z "$RESUME" ]]; then
  for step in zlib libvpx opus dav1d svtav1 freetype harfbuzz zimg; do
    ( "build_$step" )
  done
fi
# The C++ runtime links statically through --extra-libs below; the .pc files'
# -lstdc++ would add the DLL's import library as well.
sed -i -e 's/-lstdc++//g' "$PREFIX"/lib/pkgconfig/*.pc

if compgen -G "$PREFIX/lib/*.dll.a" >/dev/null || compgen -G "$PREFIX/bin/*.dll" >/dev/null; then
  die "a dependency installed a shared library: $(ls "$PREFIX"/lib/*.dll.a "$PREFIX"/bin/*.dll 2>/dev/null)"
fi

# ── FFmpeg ────────────────────────────────────────────────────────────────────

CONFIGURE_FLAGS=(
  --prefix="$FAKE_PREFIX"
  --arch=x86_64 --target-os=mingw32 --cc=gcc --cxx=g++
  --enable-shared --disable-static
  --disable-autodetect
  --enable-w32threads
  --enable-d3d11va --enable-dxva2 --enable-mediafoundation
  --enable-zlib --enable-bzlib --enable-iconv
  --enable-libvpx --enable-libopus --enable-libdav1d --enable-libsvtav1
  --enable-libfreetype --enable-libharfbuzz --enable-libzimg
  --disable-encoder=prores,prores_aw
  --disable-decoder=prores_raw
  --disable-ffplay --disable-doc --disable-debug
  --pkg-config=pkg-config --pkg-config-flags=--static
  --extra-cflags="-I$PREFIX/include"
  --extra-ldflags="-L$PREFIX/lib -static-libgcc -static-libstdc++"
  # The C++ runtime (harfbuzz, zimg), winpthread, iconv and bzip2 link
  # statically, so the DLLs depend on Windows system DLLs only.
  --extra-libs="-Wl,-Bstatic -lstdc++ -lwinpthread -liconv -lbz2 -Wl,-Bdynamic"
)

if [[ -z "$RESUME" || "${PM_FFMPEG_ASSEMBLE_ONLY:-0}" != 1 ]]; then
cd "$(src_of ffmpeg)"
# Windows-only FFmpeg patches (patches/windows), on the freshly extracted source.
for p in "$HERE"/patches/windows/*.patch; do
  [[ -f "$p" ]] || continue
  log "patch $(basename "$p")"
  patch -p1 --forward --batch < "$p" || die "patch failed: $p"
done
log "configure FFmpeg $(version_of ffmpeg)"
if ! ./configure "${CONFIGURE_FLAGS[@]}" > "$WORK/ffmpeg-configure.log" 2>&1; then
  tail -n 40 ffbuild/config.log >&2 || true
  die "FFmpeg configure failed (log: $WORK/ffmpeg-configure.log, ffbuild/config.log)"
fi
for forbidden in CONFIG_GPL CONFIG_NONFREE CONFIG_LIBX264 CONFIG_LIBX265; do
  grep -q "^#define $forbidden 0$" config.h || die "$forbidden is not 0 in config.h"
done

log "build FFmpeg (jobs: $JOBS)"
make -j"$JOBS" >"$WORK/ffmpeg-make.log" 2>&1 || { tail -n 60 "$WORK/ffmpeg-make.log" >&2; die "FFmpeg build failed"; }
make install DESTDIR="$STAGE" >"$WORK/ffmpeg-install.log" 2>&1 || { tail -n 40 "$WORK/ffmpeg-install.log" >&2; die "FFmpeg install failed"; }
fi

# ── Assemble the output ───────────────────────────────────────────────────────

log "assemble $OUT"
rm -rf "$OUT"
mkdir -p "$OUT/bin" "$OUT/lib" "$OUT/share/licenses"
cp -R "$STAGE$FAKE_PREFIX/include" "$OUT/"
cp "$STAGE$FAKE_PREFIX"/bin/*.dll "$STAGE$FAKE_PREFIX"/bin/*.exe "$OUT/bin/"
# MSVC import libraries: FFmpeg installs them next to the DLLs or in lib/.
cp "$STAGE$FAKE_PREFIX"/bin/*.lib "$OUT/lib/" 2>/dev/null || true
cp "$STAGE$FAKE_PREFIX"/lib/*.lib "$OUT/lib/" 2>/dev/null || true
ls "$OUT"/lib/avcodec.lib >/dev/null 2>&1 || die "no MSVC import libraries (is lib.exe on PATH?)"
# MSYS2 runtime DLLs GCC links dynamically (thread runtime, C++ runtime,
# bzip2, iconv), copied beside FFmpeg with their licenses. Only these.
RUNTIME="libwinpthread-1.dll libstdc++-6.dll libgcc_s_seh-1.dll libbz2-1.dll libiconv-2.dll libcharset-1.dll"
declare -A LICENSE_OF=([libwinpthread-1.dll]=winpthreads [libstdc++-6.dll]=gcc-libs [libgcc_s_seh-1.dll]=gcc-libs
  [libbz2-1.dll]=bzip2 [libiconv-2.dll]=libiconv [libcharset-1.dll]=libiconv)
pending=("$OUT"/bin/*.dll "$OUT"/bin/*.exe)
while ((${#pending[@]})); do
  file="${pending[0]}"; pending=("${pending[@]:1}")
  while read -r dep; do
    [[ " $RUNTIME " == *" $dep "* && ! -f "$OUT/bin/$dep" ]] || continue
    cp "/ucrt64/bin/$dep" "$OUT/bin/"
    mkdir -p "$OUT/share/licenses/${LICENSE_OF[$dep]}"
    cp -R /ucrt64/share/licenses/"${LICENSE_OF[$dep]}"/. "$OUT/share/licenses/${LICENSE_OF[$dep]}/" 2>/dev/null || true
    pending+=("$OUT/bin/$dep")
  done < <(objdump -p "$file" | sed -n 's/^\tDLL Name: //p')
done
for i in "${!NAMES[@]}"; do
  name="${NAMES[$i]}"
  [[ "$name" == meson ]] && continue
  mkdir -p "$OUT/share/licenses/$name"
  IFS=',' read -r -a files <<<"${LICENSE_FILES[$i]}"
  for file in "${files[@]}"; do
    cp "$SRC/${DIRS[$i]}/$file" "$OUT/share/licenses/$name/$(basename "$file")"
  done
done

# Every DLL must depend on Windows system DLLs or our own FFmpeg DLLs only.
for dll in "$OUT"/bin/*.dll "$OUT"/bin/*.exe; do
  objdump -p "$dll" | sed -n 's/^\tDLL Name: //p' | while read -r dep; do
    case "${dep,,}" in
      av*.dll|sw*.dll|postproc*.dll|libwinpthread-1.dll|libstdc++-6.dll|libgcc_s_seh-1.dll|libbz2-1.dll|libiconv-2.dll|libcharset-1.dll|kernel32.dll|user32.dll|gdi32.dll|advapi32.dll|ole32.dll|oleaut32.dll|shell32.dll|bcrypt.dll|ws2_32.dll|secur32.dll|mfplat.dll|mf.dll|mfuuid.dll|strmiids.dll|d3d11.dll|dxgi.dll|psapi.dll|shlwapi.dll|api-ms-win-*|ucrtbase.dll|msvcrt.dll|vcruntime*.dll) ;;
      *) die "$(basename "$dll") depends on $dep" ;;
    esac
  done
done

"$OUT/bin/ffmpeg.exe" -hide_banner -buildconf > "$OUT/buildconf.txt"
log "done: $OUT"
