#!/usr/bin/env bash
# Shared by the release builder and the optional Noble archive installer.

gtk_runtime_version_pattern='^4[.]14[.]5[+]ds-0ubuntu0[.][0-9]+[+]jterm[1-9][0-9]*$'
gtk_runtime_hash_pattern='^[0-9a-f]{64}$'

read_private_gtk_manifest() {
    local manifest="$1" version digest
    [[ -f ${manifest} && ! -L ${manifest} ]] || return 1
    { IFS= read -r version && IFS= read -r digest; } < "${manifest}" || return 1
    [[ ${version} == version=* && ${digest} == sha256=* ]] || return 1
    [[ ${version#version=} =~ ${gtk_runtime_version_pattern} \
        && ${digest#sha256=} =~ ${gtk_runtime_hash_pattern} ]] || return 1
    cmp -s -- "${manifest}" <(printf '%s\n' "${version}" "${digest}") || return 1
    printf '%s\n' "${version#version=}" "${digest#sha256=}"
}

stage_private_gtk_runtime() {
    local deb="$1" extraction="$2" root="$3" target="$4"
    local multiarch="usr/lib/x86_64-linux-gnu" package_version library digest runtime_dir
    [[ ${target} == x86_64-unknown-linux-gnu && ${deb} == /* && -f ${deb} ]] \
        || die "private GTK requires an amd64 Linux release and a local runtime package"
    [[ "$(dpkg-deb -f "${deb}" Package)" == libgtk-4-1 \
        && "$(dpkg-deb -f "${deb}" Source)" == gtk4 \
        && "$(dpkg-deb -f "${deb}" Architecture)" == amd64 ]] \
        || die "expected the Noble amd64 libgtk-4-1 package from gtk4"
    package_version="$(dpkg-deb -f "${deb}" Version)"
    [[ ${package_version} =~ ${gtk_runtime_version_pattern} ]] \
        || die "expected a Noble GTK runtime with a +jterm version suffix"
    extraction="$(realpath -m -- "${extraction}")"
    dpkg-deb -x "${deb}" "${extraction}"
    library="$(realpath -e -- "${extraction}/${multiarch}/libgtk-4.so.1")"
    [[ ${library%/*} == "${extraction}/${multiarch}" && ${library##*/} == libgtk-4.so.1.* \
        && -f ${library} && -s ${library} \
        && "$(patchelf --print-soname "${library}")" == libgtk-4.so.1 ]] \
        || die "invalid private GTK runtime ELF"
    local binary="${root}/bin/anvil"
    local binary_needed binary_rpath library_header binary_header
    binary_needed="$(patchelf --print-needed "${binary}")"
    binary_rpath="$(patchelf --print-rpath "${binary}")"
    library_header="$(LC_ALL=C readelf -h "${library}")"
    binary_header="$(LC_ALL=C readelf -h "${binary}")"
    [[ ${library_header} == *ELF64*'Advanced Micro Devices X86-64'* \
        && ${binary_header} == *ELF64*'Advanced Micro Devices X86-64'* \
        && $'\n'"${binary_needed}"$'\n' == *$'\nlibgtk-4.so.1\n'* \
        && -z ${binary_rpath} ]] \
        || die "expected an amd64 release linked directly to system GTK without an ELF search path"
    digest="$(sha256sum < "${library}")"
    digest="${digest%% *}"
    runtime_dir="lib/anvil/gtk-${digest}"
    install -D -m 0644 -- "${library}" "${root}/${runtime_dir}/libgtk-4.so.1"
    install -D -m 0644 -- "${extraction}/usr/share/doc/libgtk-4-1/copyright" \
        "${root}/share/doc/anvil/Gtk4-COPYRIGHT"
    printf 'version=%s\nsha256=%s\n' "${package_version}" "${digest}" \
        > "${root}/lib/anvil/gtk-runtime"
    patchelf --set-rpath "\$ORIGIN/../${runtime_dir}" "${binary}"
}

check_private_gtk_install() {
    local manifest="$1" contents base_version package status
    contents="$(read_private_gtk_manifest "${manifest}")" || die "invalid private GTK runtime manifest"
    GTK_RUNTIME_SHA="${contents#*$'\n'}"
    base_version="${contents%$'\n'*}"
    base_version="${base_version%+jterm*}"
    [[ $(uname -m) == x86_64 ]] || die "private GTK requires amd64 Ubuntu Noble"
    for package in libgtk-4-1:amd64 libgtk-4-common; do
        status="$(dpkg-query -W -f='${db:Status-Status} ${Version}' "${package}")" \
            || die "private GTK requires the matching Ubuntu Noble ${package} package"
        [[ ${status} == "installed ${base_version}" ]] \
            || die "private GTK requires ${package} at ${base_version}"
    done
    GTK_RUNTIME_SOURCE="${manifest%/*}/gtk-${GTK_RUNTIME_SHA}/libgtk-4.so.1"
    local digest
    [[ -f ${GTK_RUNTIME_SOURCE} && ! -L ${GTK_RUNTIME_SOURCE} ]] \
        || die "private GTK library is missing"
    digest="$(sha256sum < "${GTK_RUNTIME_SOURCE}")"
    [[ ${digest%% *} == "${GTK_RUNTIME_SHA}" ]] || die "private GTK library failed checksum"
}
