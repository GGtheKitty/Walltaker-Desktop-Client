#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dist_dir="${project_dir}/dist"
app_dir="${dist_dir}/Walltaker_Desktop_Client.AppDir"
tools_dir="${project_dir}/target/appimage-tools"
icon_path="${app_dir}/usr/share/icons/hicolor/256x256/apps/walltaker-desktop-client.png"

case "$(uname -m)" in
    x86_64) appimage_arch="x86_64" ;;
    aarch64|arm64) appimage_arch="aarch64" ;;
    *)
        echo "Unsupported AppImage architecture: $(uname -m)" >&2
        exit 1
        ;;
esac

linuxdeploy="${LINUXDEPLOY:-${tools_dir}/linuxdeploy-${appimage_arch}.AppImage}"
output_path="${dist_dir}/Walltaker_Desktop_Client-${appimage_arch}.AppImage"

if [[ ! -x "${linuxdeploy}" ]]; then
    mkdir -p "${tools_dir}"
    download_url="https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-${appimage_arch}.AppImage"
    echo "Downloading linuxdeploy for ${appimage_arch}..."
    if command -v curl >/dev/null 2>&1; then
        curl --fail --location --output "${linuxdeploy}" "${download_url}"
    elif command -v wget >/dev/null 2>&1; then
        wget --output-document="${linuxdeploy}" "${download_url}"
    else
        echo "Install curl or wget, or set LINUXDEPLOY to a linuxdeploy executable." >&2
        exit 1
    fi
    chmod +x "${linuxdeploy}"
fi

echo "Building the release binary..."
cargo build --manifest-path "${project_dir}/Cargo.toml" --release --locked

rm -rf "${app_dir}"
rm -f "${output_path}"
mkdir -p \
    "${app_dir}/usr/bin" \
    "${app_dir}/usr/share/applications" \
    "$(dirname "${icon_path}")"

install -m 755 \
    "${project_dir}/target/release/walltaker_desktop_client" \
    "${app_dir}/usr/bin/walltaker_desktop_client"
install -m 644 \
    "${project_dir}/packaging/walltaker-desktop-client.desktop" \
    "${app_dir}/usr/share/applications/walltaker-desktop-client.desktop"
if command -v magick >/dev/null 2>&1; then
    magick "${project_dir}/assets/app_icon.png" -resize 256x256! "${icon_path}"
elif command -v convert >/dev/null 2>&1; then
    convert "${project_dir}/assets/app_icon.png" -resize 256x256! "${icon_path}"
else
    echo "ImageMagick is required to create the standard-size AppImage icon." >&2
    exit 1
fi

echo "Bundling the AppImage..."
(
    cd "${dist_dir}"
    ARCH="${appimage_arch}" APPIMAGE_EXTRACT_AND_RUN=1 "${linuxdeploy}" \
        --appdir "${app_dir}" \
        --executable "${app_dir}/usr/bin/walltaker_desktop_client" \
        --desktop-file "${app_dir}/usr/share/applications/walltaker-desktop-client.desktop" \
        --icon-file "${icon_path}" \
        --library "/usr/lib/$(gcc -print-multiarch)/libayatana-appindicator3.so.1" \
        --exclude-library 'libwayland-*' \
        --output appimage
)

echo "Finished. AppImage output:"
echo "${output_path}"
