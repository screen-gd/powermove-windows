#!/usr/bin/env bash
# Builds the native libraries pm-media links statically on Windows x64: the
# Windows counterpart of build.sh (dav1d, OpenEXRCore, libjpeg-turbo from the
# same pinned sources.lock), compiled with MSVC so Rust's MSVC target links them.
#
#   powershell -File engine/third_party/ffmpeg/build-windows.ps1 engine/crates/pm-media/native/build-windows.sh
#
# (the launcher imports MSVC's environment and runs this in MSYS2's UCRT64 shell).
# build.rs runs it the same way when its staged build is missing.
#
# Output (outside the repository):
#   $PM_MEDIA_NATIVE_DIR (default %LOCALAPPDATA%\powermove-engine\media-native\out)
#     lib/dav1d.lib, lib/OpenEXRCore-3_5.lib (plus OpenEXR's vendored deflate,
#     zstd, and OpenJPH libraries), lib/turbojpeg.lib, include/, stamp
#
# Environment: PM_MEDIA_NATIVE_DIR, PM_MEDIA_NATIVE_WORK, PM_MEDIA_NATIVE_DOWNLOADS,
# PM_MEDIA_NATIVE_JOBS (default 4), PM_MEDIA_NATIVE_STAMP (build.rs's stamp).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCK="$HERE/sources.lock"
CACHE="$(cygpath -u "${PM_ENGINE_CACHE:-$LOCALAPPDATA/powermove-engine}")/media-native"
OUT="$(cygpath -u "${PM_MEDIA_NATIVE_DIR:-$CACHE/out}")"
WORK="$(cygpath -u "${PM_MEDIA_NATIVE_WORK:-$CACHE/work}")"
DOWNLOADS="$(cygpath -u "${PM_MEDIA_NATIVE_DOWNLOADS:-$CACHE/downloads}")"
JOBS="${PM_MEDIA_NATIVE_JOBS:-4}"

log() { printf '\n==> %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

for tool in cl.exe lib.exe dumpbin.exe cmake ninja python3 curl sha256sum tar xz nasm; do
  command -v "$tool" >/dev/null 2>&1 || die "missing build tool: $tool"
done
PYTHON="$(command -v python3)"

unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS LIBS CPATH C_INCLUDE_PATH CPLUS_INCLUDE_PATH \
  LIBRARY_PATH PKG_CONFIG_PATH CMAKE_PREFIX_PATH MAKEFLAGS
export PKG_CONFIG_LIBDIR="/nonexistent" PKG_CONFIG_PATH=""
export LC_ALL=C TZ=UTC CC=cl CXX=cl
# MSVC's link.exe ahead of MSYS2's coreutils link.
export PATH="$(dirname "$(command -v cl.exe)"):$PATH"

NAMES=(); VERSIONS=(); SHAS=(); DIRS=(); URLS=()
while read -r name version sha dir license url rest; do
  [[ -z "$name" || "$name" == \#* ]] && continue
  [[ -n "$url" && -z "$rest" ]] || die "malformed line in sources.lock for $name"
  [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "bad sha256 for $name"
  NAMES+=("$name"); VERSIONS+=("$version"); SHAS+=("$sha"); DIRS+=("$dir"); URLS+=("$url")
done < <(tr -d '\r' < "$LOCK")

idx() { local i; for i in "${!NAMES[@]}"; do [[ "${NAMES[$i]}" == "$1" ]] && { echo "$i"; return 0; }; done; die "unknown source $1"; }
archive() { local i; i="$(idx "$1")"; printf '%s/%s' "$DOWNLOADS" "${URLS[$i]##*/}"; }
src_of() { echo "$WORK/src/${DIRS[$(idx "$1")]}"; }
winpath() { cygpath -m "$1"; }

fetch() {
  local i file actual; i="$(idx "$1")"; file="$(archive "$1")"
  if [[ -f "$file" && "$(sha256sum "$file" | cut -d' ' -f1)" == "${SHAS[$i]}" ]]; then return 0; fi
  log "fetch $1 ${VERSIONS[$i]}"
  mkdir -p "$DOWNLOADS"; rm -f "$file.partial"
  curl -fsSL --retry 3 --connect-timeout 30 --proto '=https' --tlsv1.2 -o "$file.partial" "${URLS[$i]}" \
    || die "download failed: ${URLS[$i]}"
  actual="$(sha256sum "$file.partial" | cut -d' ' -f1)"
  [[ "$actual" == "${SHAS[$i]}" ]] || { rm -f "$file.partial"; die "checksum mismatch for $1: got $actual"; }
  mv "$file.partial" "$file"
}

extract() {
  local i file; i="$(idx "$1")"; file="$(archive "$1")"
  [[ "$(sha256sum "$file" | cut -d' ' -f1)" == "${SHAS[$i]}" ]] || die "cached archive for $1 changed"
  MSYS=winsymlinks:lnk tar -xf "$file" -C "$WORK/src" --no-same-owner
  [[ -d "$WORK/src/${DIRS[$i]}" ]] || die "archive for $1 did not contain ${DIRS[$i]}/"
}

# build.rs passes its own stamp; by hand, the content of the inputs.
STAMP="${PM_MEDIA_NATIVE_STAMP:-$( { tr -d '\r' < "$LOCK"; tr -d '\r' < "$HERE/build-windows.sh"; printf 'x86_64-windows'; } | sha256sum | cut -d' ' -f1)}"
if [[ -f "$OUT/stamp" && "$(cat "$OUT/stamp")" == "$STAMP" ]]; then
  log "up to date: $OUT"
  exit 0
fi

log "workspace $WORK"
rm -rf "$WORK"
mkdir -p "$WORK/src" "$WORK/prefix"
for n in "${NAMES[@]}"; do fetch "$n"; extract "$n"; done
PREFIX="$WORK/prefix"
# /MD: the dynamic C runtime Rust's MSVC target links. /Z7-free release builds.
CMAKE_MSVC=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=cl -DCMAKE_CXX_COMPILER=cl
  -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL -DCMAKE_POLICY_DEFAULT_CMP0091=NEW -DBUILD_SHARED_LIBS=OFF)

log "build dav1d"
"$PYTHON" -I "$(src_of meson)/meson.py" setup "$(winpath "$WORK/build/dav1d")" "$(winpath "$(src_of dav1d)")" \
  --prefix="$(winpath "$PREFIX")" --libdir=lib --buildtype=release --default-library=static -Db_vscrt=md \
  --wrap-mode=nofallback -Db_ndebug=true \
  -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false -Denable_asm=true
"$PYTHON" -I "$(src_of meson)/meson.py" compile -C "$(winpath "$WORK/build/dav1d")" -j "$JOBS"
"$PYTHON" -I "$(src_of meson)/meson.py" install -C "$(winpath "$WORK/build/dav1d")"

log "build OpenEXRCore"
cmake -S "$(winpath "$(src_of openexr)")" -B "$(winpath "$WORK/build/openexr")" "${CMAKE_MSVC[@]}" \
  -DBUILD_TESTING=OFF -DOPENEXR_BUILD_TOOLS=OFF -DOPENEXR_BUILD_EXAMPLES=OFF -DOPENEXR_BUILD_PYTHON=OFF -DOPENEXR_INSTALL=OFF \
  -DOPENEXR_FORCE_INTERNAL_DEFLATE=ON -DOPENEXR_FORCE_INTERNAL_ZSTD=ON -DOPENEXR_FORCE_INTERNAL_OPENJPH=ON -DOPENEXR_FORCE_INTERNAL_IMATH=ON \
  -DFETCHCONTENT_FULLY_DISCONNECTED=ON -DFETCHCONTENT_SOURCE_DIR_IMATH="$(winpath "$(src_of imath)")" \
  -DOPENEXR_ENABLE_THREADING=ON
cmake --build "$(winpath "$WORK/build/openexr")" --target OpenEXRCore -j "$JOBS"

log "build libjpeg-turbo"
cmake -S "$(winpath "$(src_of libjpeg-turbo)")" -B "$(winpath "$WORK/build/libjpeg-turbo")" "${CMAKE_MSVC[@]}" \
  -DCMAKE_INSTALL_PREFIX="$(winpath "$PREFIX")" -DENABLE_SHARED=OFF -DENABLE_STATIC=ON -DWITH_TURBOJPEG=ON \
  -DWITH_JAVA=OFF -DWITH_TOOLS=OFF -DWITH_TESTS=OFF -DWITH_SIMD=ON -DCMAKE_ASM_NASM_COMPILER="$(winpath "$(command -v nasm)")"
cmake --build "$(winpath "$WORK/build/libjpeg-turbo")" --target turbojpeg-static -j "$JOBS"

log "stage $OUT"
rm -rf "$OUT.partial"
mkdir -p "$OUT.partial/lib" "$OUT.partial/include/openexr" "$OUT.partial/include/turbojpeg"
# meson names MSVC static libraries libX.a; the linker takes them by name.
cp "$PREFIX/lib/libdav1d.a" "$OUT.partial/lib/dav1d.lib"
cp -R "$PREFIX/include/dav1d" "$OUT.partial/include/"
cp "$(find "$WORK/build/libjpeg-turbo" -name 'turbojpeg-static.lib' | head -n 1)" "$OUT.partial/lib/turbojpeg.lib"
cp "$(src_of libjpeg-turbo)/src/turbojpeg.h" "$OUT.partial/include/turbojpeg/"
while IFS= read -r lib; do cp "$lib" "$OUT.partial/lib/"; done < <(find "$WORK/build/openexr" -name '*.lib' -not -path '*Imath*')
cp "$(src_of openexr)"/src/lib/OpenEXRCore/openexr*.h "$OUT.partial/include/openexr/"
cp "$WORK/build/openexr/cmake/OpenEXRCore/openexr_version.h" "$OUT.partial/include/openexr/"
for h in OpenEXRConfig.h IlmThreadConfig.h IexConfig.h; do cp "$WORK/build/openexr/cmake/$h" "$OUT.partial/include/openexr/"; done
mkdir -p "$OUT.partial/include/openexr/Imath"
cp "$WORK/build/openexr/_deps/imath-build/config/ImathConfig.h" "$OUT.partial/include/openexr/Imath/"
[[ -f "$OUT.partial/include/openexr/openexr_config.h" ]] || die "openexr_config.h missing"
[[ -f "$OUT.partial/lib/OpenEXRCore-3_5.lib" ]] || die "OpenEXRCore-3_5.lib missing: $(ls "$OUT.partial/lib")"
# Every archive is x64 and the entry points pm-media binds are defined.
for archive in "$OUT.partial/lib/"*.lib; do
  dumpbin.exe -nologo -headers "$(winpath "$archive")" | grep -q 'machine (x64)' || die "not x64: $archive"
done
DEFINED="$(for archive in "$OUT.partial/lib/"*.lib; do dumpbin.exe -nologo -linkermember:1 "$(winpath "$archive")"; done)"
for sym in ZSTD_createDCtx libdeflate_alloc_decompressor dav1d_open exr_start_read tj3Init tj3Decompress8 tj3Decompress12; do
  grep -qw "$sym" <<<"$DEFINED" || die "$sym is not defined in the staged archives"
done
for n in dav1d openexr libjpeg-turbo; do mkdir -p "$OUT.partial/share/licenses/$n"; done
cp "$(src_of dav1d)/COPYING" "$OUT.partial/share/licenses/dav1d/"
cp "$(src_of openexr)/LICENSE.md" "$OUT.partial/share/licenses/openexr/"
cp "$(src_of libjpeg-turbo)/LICENSE.md" "$(src_of libjpeg-turbo)/README.ijg" "$OUT.partial/share/licenses/libjpeg-turbo/"
cp "$(src_of libjpeg-turbo)/src/spng/LICENSE" "$OUT.partial/share/licenses/libjpeg-turbo/spng-LICENSE"
cp "$(src_of libjpeg-turbo)/src/spng/zlib/LICENSE" "$OUT.partial/share/licenses/libjpeg-turbo/zlib-LICENSE"
ls "$OUT.partial/lib" > "$OUT.partial/libs.txt"
echo "$STAMP" > "$OUT.partial/stamp"
rm -rf "$OUT"
mv "$OUT.partial" "$OUT"
rm -rf "$WORK"
log "done: $OUT"
cat "$OUT/libs.txt"
