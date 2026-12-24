# dmgbuild settings for the Maple Work installer window, used by
# scripts/macos-release-app.sh. dmgbuild writes .DS_Store itself, so no Finder
# or AppleScript runs. Positions are icon centers in Finder points.
import os.path

app = defines["app"]  # noqa: F821 (dmgbuild provides defines)
artwork = defines["artwork"]  # noqa: F821
size = defines["size"]  # noqa: F821

# Do not set hide_extensions: it writes FinderInfo onto the signed app, which
# then fails the updater's `codesign --verify --strict`.
files = [app]
symlinks = {"Applications": "/Applications"}

# 660x400 and 1320x800 in one TIFF.
background = os.path.join(artwork, "background.tiff")
icon = os.path.join(artwork, "VolumeIcon.icns")

format = "UDZO"
filesystem = "HFS+"

window_rect = ((200, 120), (660, 400))
default_view = "icon-view"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False

icon_size = 128
text_size = 13
icon_locations = {
    os.path.basename(app): (175, 212),
    "Applications": (485, 212),
}
