#!/bin/sh
# Cross-compile the shell for aarch64 musl with the Skia renderer on an x86
# runner. Same method as scripts/cross-sysroot.sh + scripts/cross-shell.sh
# (armv7). Usage: cross-aarch64.sh SYSROOT OUT
set -e
S=$(realpath -m "$1"); OUT=$(realpath -m "$2")
REPO=$(cd "$(dirname "$0")/../.." && pwd)
sudo apt-get update -qq && sudo apt-get install -y -qq clang lld llvm libclang-dev pkg-config ninja-build python3 file
M=https://dl-cdn.alpinelinux.org/alpine/edge
curl -fsSL "$M/main/x86_64/" | grep -o 'apk-tools-static-[0-9][^"]*\.apk' | head -1 > /tmp/apkname
curl -fsSL "$M/main/x86_64/$(cat /tmp/apkname)" | tar -xz -C /tmp sbin/apk.static 2>/dev/null || true
mkdir -p "$S"
sudo /tmp/sbin/apk.static --arch aarch64 -X $M/main -X $M/community -U --allow-untrusted --root "$S" --initdb --no-scripts \
	add musl-dev gcc g++ libgcc libstdc++-dev eudev-dev libinput-dev libdrm-dev mesa-dev libxkbcommon-dev fontconfig-dev freetype-dev libseat-dev gstreamer-dev gst-plugins-base-dev
sudo chown -R "$USER" "$S"
C=$(dirname "$(dirname "$(find "$S/usr/include/c++" -path '*/bits/c++config.h' | head -1)")")
V=$(dirname "$C")
for t in aarch64-unknown-linux-musl aarch64-linux-musl; do
	[ -e "$V/$t" ] || ln -s "$(basename "$C")" "$V/$t"
done
G=$(ls -d "$S"/usr/lib/gcc/*/ | head -1)
for t in aarch64-unknown-linux-musl aarch64-linux-musl; do
	[ -e "$S/usr/lib/gcc/$t" ] || ln -s "$(basename "$G")" "$S/usr/lib/gcc/$t"
done
T=aarch64-alpine-linux-musl
for c in clang clang++; do
	o=/tmp/cc-aarch64; [ $c = clang++ ] && o=/tmp/cxx-aarch64
	cat > $o <<WRAP
#!/bin/sh
for a do shift; case "\$a" in --target=*) ;; *) set -- "\$@" "\$a" ;; esac; done
exec $c --target=$T --sysroot=$S -fuse-ld=lld "\$@"
WRAP
	chmod +x $o
done
export CC_aarch64_unknown_linux_musl=/tmp/cc-aarch64
export CXX_aarch64_unknown_linux_musl=/tmp/cxx-aarch64
export AR_aarch64_unknown_linux_musl=llvm-ar
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=/tmp/cc-aarch64
export RUSTFLAGS="-C target-feature=-crt-static"
export CARGO_PROFILE_RELEASE_STRIP=false
export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_SYSROOT_DIR=$S
export PKG_CONFIG_LIBDIR=$S/usr/lib/pkgconfig:$S/usr/share/pkgconfig
export SDKTARGETSYSROOT=$S
export BINDGEN_EXTRA_CLANG_ARGS="--target=$T --sysroot=$S"
cd "$REPO/shell"
cargo build --release --target aarch64-unknown-linux-musl --no-default-features --features device-skia --bin cheip-shell
cp target/aarch64-unknown-linux-musl/release/cheip-shell "$OUT"
llvm-strip "$OUT"
file "$OUT"
