#!/bin/bash
# Runs inside the build box. Same steps as .github/workflows/fajita.yml.
# /src = the repository (read only), /state = kept between builds, /out = result.
set -euo pipefail
DEVICE=oneplus-fajita
MODE="${1:-image}"        # image = packages + boot.img + system image; pkg = packages only
export HOME=/state/home
sudo mkdir -p /state/home /state/src /out && sudo chown build /state /state/home /state/src /out
git config --global --add safe.directory '*'
git config --global user.name local && git config --global user.email local@example.invalid

# Fresh copy of the source, with uncommitted changes, without build output
rm -rf /state/src && mkdir -p /state/src
tar -C /src --exclude=./shell/target --exclude='./apps/*/target' --exclude=./out --exclude=./ota -cf - . | tar -C /state/src -xf -
cd /state/src
VER="$(tr -d ' \n' < RELEASE)"
sed -i "0,/^version = .*/s//version = \"$VER\"/" shell/Cargo.toml
sed -i "s/^pkgver=.*/pkgver=$VER/" packaging/cheip-shell/APKBUILD packaging/postmarketos-ui-cheip/APKBUILD

if [ ! -e "$HOME/.config/pmbootstrap_v3.cfg" ] && [ ! -e "$HOME/.config/pmbootstrap.cfg" ]; then
	yes "" | pmbootstrap init || true
fi
pmbootstrap config device "$DEVICE"
pmbootstrap config user cheip
pmbootstrap config hostname cheip-os
pmbootstrap config timezone "${CHEIP_TZ:-UTC}"
pmbootstrap config locale en_US.UTF-8
pmbootstrap config jobs "$(nproc)"
WORK="$(pmbootstrap config work)"
APORTS="$(pmbootstrap config aports)"

# One signing key, kept between builds: a phone that trusts it takes later packages
sudo mkdir -p "$WORK/config_abuild" "$WORK/config_apk_keys"
if ! sudo test -e "$WORK/config_abuild/cheip-os.rsa"; then
	openssl genrsa -out /tmp/k.rsa 2048
	sudo install -m600 /tmp/k.rsa "$WORK/config_abuild/cheip-os.rsa" && rm /tmp/k.rsa
fi
sudo openssl rsa -in "$WORK/config_abuild/cheip-os.rsa" -pubout -out /tmp/k.pub
cp /tmp/k.pub keys/cheip-os.rsa.pub
sudo cp /tmp/k.pub "$WORK/config_abuild/cheip-os.rsa.pub"
sudo cp /tmp/k.pub "$WORK/config_apk_keys/cheip-os.rsa.pub"
echo 'PACKAGER_PRIVKEY="/home/pmos/.abuild/cheip-os.rsa"' | sudo tee "$WORK/config_abuild/abuild.conf" >/dev/null
sudo chown -R 12345:12345 "$WORK/config_abuild"

(cd shell && cargo metadata --format-version 1 > /dev/null) || true
git add -A >/dev/null && git commit -qm "local build $VER" || true

rm -rf "$APORTS/cheip" && mkdir -p "$APORTS/cheip"
cp -r packaging/cheip-shell packaging/postmarketos-ui-cheip "$APORTS/cheip/"
cp -r devices/oneplus-fajita/pkg "$APORTS/cheip/cheip-device-oneplus-fajita"
git archive --format=tar.gz --prefix="cheip-os-$VER/" -o "$APORTS/cheip/cheip-shell/cheip-os-$VER.tar.gz" HEAD
cp keys/cheip-os.rsa.pub "$APORTS/cheip/postmarketos-ui-cheip/"
pmbootstrap checksum cheip-shell postmarketos-ui-cheip cheip-device-oneplus-fajita
pmbootstrap config ui cheip
pmbootstrap config extra_packages cheip-device-oneplus-fajita

PKGS="${CHEIP_PKGS:-cheip-shell postmarketos-ui-cheip cheip-device-oneplus-fajita}"
pmbootstrap build --force --arch aarch64 $PKGS || {
	grep -E "^error|-->|error\[|panicked|ld:" "$WORK/log.txt" | tail -n 60
	tail -n 80 "$WORK/log.txt"; exit 1; }
mkdir -p /out/packages && sudo sh -c "cp -f $WORK/packages/*/aarch64/cheip-*.apk $WORK/packages/*/aarch64/postmarketos-ui-cheip-*.apk /out/packages/ 2>/dev/null" || true
cp keys/cheip-os.rsa.pub /out/packages/
[ "$MODE" = pkg ] && { ls -l /out/packages; exit 0; }

pmbootstrap -y install --zap --password 147147 || { tail -n 120 "$WORK/log.txt"; exit 1; }
rm -rf /state/export && mkdir -p /state/export && pmbootstrap export /state/export
for f in /state/export/*.img; do sudo cp -L "$f" /out/; done
(cd /out && sudo sh -c 'sha256sum *.img > SHA256SUMS' && cat SHA256SUMS)
echo "version $VER" | sudo tee /out/image-info.txt
