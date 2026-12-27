# dmgbuild settings for scripts/dmg.sh, which passes `app` and `background`.
# Positions match the arrow in assets/dmg-background.svg.
app = defines["app"]  # noqa: F821 (dmgbuild provides `defines`)
background = defines["background"]  # noqa: F821

format = "UDZO"
files = [(app, "Quarter.app")]
symlinks = {"Applications": "/Applications"}

# The background is 660x420; the window is taller by its title bar.
window_rect = ((200, 200), (660, 448))
default_view = "icon-view"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False

icon_size = 128
text_size = 13
icon_locations = {"Quarter.app": (180, 190), "Applications": (480, 190)}
