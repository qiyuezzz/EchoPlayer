%global debug_package %{nil}

%{!?pkg_version:%global pkg_version 0.1.0}
%{!?pkg_release:%global pkg_release 1}

Name:           echoplayer
Version:        %{pkg_version}
Release:        %{pkg_release}%{?dist}
Summary:        QQ Music desktop player built with GTK4 and libadwaita

License:        Unspecified
URL:            https://github.com/qiyuezzz/EchoPlayer

Requires:       gtk4 >= 4.14
Requires:       libadwaita >= 1.5
Requires:       webkitgtk6.0
Requires:       hicolor-icon-theme
Requires:       gstreamer1-plugins-good
Requires:       gstreamer1-plugins-bad-free
Recommends:     gstreamer1-plugin-libav
Recommends:     gstreamer1-plugins-ugly-free

%description
QQ Music desktop player built with Rust, GTK4, libadwaita and WebKitGTK.
Supports searching songs and playlists, official QQ OAuth and QR login,
synced lyrics, MPRIS desktop controls, and cover art blur themes.

%install
install -Dm755 "%{project_root}/target/release/EchoPlayer" "%{buildroot}%{_bindir}/EchoPlayer"
install -Dm644 "%{project_root}/data/io.github.echoplayer.Desktop.desktop" "%{buildroot}%{_datadir}/applications/io.github.echoplayer.Desktop.desktop"
install -Dm644 "%{project_root}/data/icons/hicolor/scalable/apps/io.github.echoplayer.Desktop.svg" "%{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.echoplayer.Desktop.svg"
install -Dm644 "%{project_root}/data/icons/hicolor/symbolic/apps/io.github.echoplayer.Desktop-symbolic.svg" "%{buildroot}%{_datadir}/icons/hicolor/symbolic/apps/io.github.echoplayer.Desktop-symbolic.svg"

%check
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "%{buildroot}%{_datadir}/applications/io.github.echoplayer.Desktop.desktop"
fi

%files
%attr(0755, root, root) %{_bindir}/EchoPlayer
%attr(0644, root, root) %{_datadir}/applications/io.github.echoplayer.Desktop.desktop
%attr(0644, root, root) %{_datadir}/icons/hicolor/scalable/apps/io.github.echoplayer.Desktop.svg
%attr(0644, root, root) %{_datadir}/icons/hicolor/symbolic/apps/io.github.echoplayer.Desktop-symbolic.svg
