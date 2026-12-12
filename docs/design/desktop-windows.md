# The desktop on Windows 11

The design for #2008 (part of the epic #2027): how simee's desktop looks and behaves on Windows 11,
so it reads as a Windows app and not a macOS port. Each section gives the decision and why, then
**On main** (what the code does today, with file pointers) and **Remains** (what is left and the
issue that owns it). Decisions that belong to the owner carry **Default (owner to confirm)** and
are listed together in [Owner decisions](#owner-decisions); the work left is collected by issue in
[Remaining work](#remaining-work).

Source pointers are files and functions under `desktop/src/` on `main` at `184f0839`. Rune pointers
are the pinned rev, `abfa9db` (`desktop/Cargo.toml`), under `crates/` of the Rune checkout. The
Microsoft guidance is the Windows app design pages on learn.microsoft.com, linked in each section.

## At a glance

| Area | macOS | Windows 11 | State on main | Issue |
|---|---|---|---|---|
| Frame | Traffic lights in a 40-pt band | One 48-pt title band, caption buttons on the right | Main window and Settings done; pop-out band partial | #2017 |
| Caption buttons, Snap Layouts | Traffic lights | Rune's minimize, maximize, close; Snap Layouts on maximize hover | Done through Rune; checked on a Windows 11 machine still owed | #2017 |
| Menus | macOS menu bar | File, View, Device, Help in the band; Alt and F10 | Main window done; pop-out menu missing | #2018, #2007 |
| Materials and theme | Rune's theme, opaque | Mica, Fluent neutrals, the user's accent, system light and dark, contrast themes | Main window and Settings done; pop-outs keep the macOS theme | #2019 (closed), #2025 |
| Type | Inter, 13-pt body | Segoe UI Variable, the Fluent ramp, Cascadia Mono | Fonts done; ramp only in Settings and the menu bar | #2020 |
| Icons | 24-pt stroke set | Fluent UI System Icons, bundled | Done (76 glyphs) | #2020 |
| Dialogs and focus | Sheets, AppKit focus ring | Content dialogs, two-stroke focus rectangle | Button order, Return, focus visual and dialog shape done | #2021 |
| Keyboard | ⌘ and ⌘⌥ chords | Ctrl, no Ctrl+Alt+key, labels in words | Done on a Windows build | #2015 |
| Text scale | (none) | Follows Settings > Accessibility > Text size | Rune reads it; simee's layout not checked at 150% or 225% | #2020 |
| Pop-outs, monitors | Separate windows | Per-monitor placement, Snap respected | Placement done; DPI and Snap checked on hardware owed | #2025 |
| Words | Finder, Quit | File Explorer, Exit | Done on a Windows build | #2016 |
| Shell | Dock | Taskbar icon, jump list, no tray, no toasts | Icon and manifest done; jump list not | #2011, #2016 |

## How the look is chosen

The window draws one of two looks: macOS's (the original) and Windows'. A Windows build draws
the Windows look; macOS and Linux builds draw macOS's. `SIMEE_LOOK=windows` picks the Windows look
on any host, so headless scenes render it on macOS and Linux.

**On main.**

- `host_look.rs`: `Look` (`Host` or `Windows`, from `SIMEE_LOOK` or a scene's
  `settings_ui.look`) and `HostLook`, one frame's facts (look, dark, contrast theme, whether Mica
  shows, the system accent) and what follows from them: the theme, the accent, the layer fills.
  `begin_frame` makes them ambient so a control deep in the tree reads `host_look::accent()`.
- `window_frame.rs`: which host's frame a window lays out for. `window_frame::host()` is the host a
  scene emulates (`settings_ui.frame`, a pop-out's `Window::frame`), else the build's.
- `type_ramp.rs`: `windows_look()` reads `SIMEE_LOOK` once at start and `type_ramp::apply` sets
  the font slots and installs the Fluent icon swap (`icons::install`). A scene's own `look` doesn't
  reach it, which is why scenes are rendered with `SIMEE_LOOK=windows` set.
- `host_terms::HOST` and `shortcut_label::host()` are the build's host (`cfg!`), not the look's.

**Remains.**

- Shortcut labels and host words follow the build, so a Windows-look scene rendered on a Mac shows
  `⌘⌥S`, "Show in Finder" and title-case macOS labels (see the scenes below). Make
  `shortcut_label::host()` and the `host_terms` lookups read `window_frame::host()` when a scene
  emulates Windows, so the scenes show what a Windows build shows. Owner: #2015 (labels) and #2016
  (words).
- `type_ramp::windows_look` is a stand-in its own doc comment marks for `HostLook` to replace; fold
  it into `host_look::Look` so one switch decides everything. Owner: #2020.

## 1. Frame and title band

**Decision.** Every simee window on Windows uses Rune's custom title bar (`App::titlebar`;
`rune/src/window/titlebar.rs`, `rune/src/platform/win32/frame.rs`). simee's existing top area is
the title band: the panes' toggles and the stage toolbar in it as on macOS, the menu bar at the
leading end of the stage's band ([Menus](#3-menus)), Rune's caption buttons at the right. The band
is 48 pt, Windows' tall title bar for a band with interactive content. **Default (owner to
confirm):** 48 pt rather than macOS's 40. The band's empty parts move the window (Rune answers them
`HTCAPTION`: a press drags, a double click maximizes, a right click opens the window menu); the
controls in it keep their presses. The frame keeps the window's standard styles, so resizing from
every edge, Aero Snap, Alt+Space and the window animations keep working, and Windows 11 rounds the
corners itself.

| Window | Band |
|---|---|
| Main | Toggles, menu bar, stage toolbar, caption buttons |
| Pop-out | Device name, toolbar, a one-menu bar (View), caption buttons |
| Settings | The title "Settings", caption buttons; no menu bar, as Windows' Settings app |

**Rejected.** The native title bar with simee's band below it (two bands, 32 pt lost, reads as a
port); a borderless window with simee's own caption buttons (Snap Layouts only appear over a real
`HTMAXBUTTON`).

**On main.**

- `window_frame.rs`: `titlebar_on(Windows)` is a 48-pt `Titlebar` with its caption buttons;
  `chrome_on(Windows)` is macOS's `panes::CHROME` with no traffic lights; `apply` installs both
  for the main window (`main.rs`, `window_frame::apply`) and every pop-out (`popout.rs`).
  `leading()` is 0 on Windows (no traffic-light inset) and `trailing()` keeps the caption buttons'
  room as Rune reports it (`Cx::chrome_insets`, 139.2 pt at 125%; 138 when nothing is reported).
- `panes::drag_band` makes the band a `.window_drag()` region on Windows as on macOS
  (`window_frame::draws_band`). The rail, grid and tabs layouts and pop-outs keep their buttons
  clear of the caption buttons (`window_frame::assert_band_on`, used by their tests).
- `settings_window.rs`: the Settings window gets the titlebar and its own band (`window_band`,
  the title at the left, draggable), sized 48 pt taller on Windows (`window_size`).
- Linux keeps its native frame; macOS's frame is unchanged (`macos_keeps_its_frame`).
- Scenes that emulate Windows draw its 48-pt band on any build (`panes::title_h`,
  `the_windows_main_scene_draws_the_windows_band`).
- The admission and New device sheets' bands drag and zoom on macOS and Windows
  (`the_window_still_drags_and_zooms_under_the_sheet`, `the_window_drags_under_the_sheet`).
- An inactive window dims its caption glyphs (`Cx::caption_color`) and a pop-out its title to
  `TextFillColorTertiary`, a contrast theme to its disabled text (`window_frame::inactive_ink`).
  The menu bar's titles keep their ink, as Win32 menu bars do. The Settings window dims its title
  and caption glyphs the same way (`an_inactive_settings_window_dims_its_title_on_windows`).
- The main window's and a pop-out's bands show simee's icon at their left, 16 pt square and 16 in
  (`window_frame::app_icon`), in color whatever the window's focus; the first control or title
  starts 16 pt past it (`window_frame::app_icon_room_on`), and a press on it moves the window.
- A maximized window keeps its 48-pt band (`a_maximized_windows_band_keeps_its_height`); Rune
  starts its client area below the 8-px border Windows hangs off the display (`fit_maximized` in
  `rune/src/platform/win32/frame.rs`), so nothing in the band is clipped.

**Remains** (#2017).

- A pop-out's band has no menu (#2018).
- A click on the app icon doesn't open the window menu, nor a double click close the window, as
  a native title bar's icon does: it moves the window like the band's blank part.

Guidance: [Title bar](https://learn.microsoft.com/en-us/windows/apps/design/basics/titlebar-design).

## 2. Caption buttons and Snap Layouts

**Decision.** Rune draws minimize, maximize and close, 46 pt each
(`Titlebar::CAPTION_BUTTON_WIDTH`), in Windows 11's style: 10-px symbols, hover and press washes,
close in Windows' red (`rune/src/window/titlebar/caption.rs`). Rune answers maximize's hit test as
`HTMAXBUTTON` (`rune/src/platform/win32/frame.rs`), so hovering it shows the Snap Layouts flyout.
simee draws none of its own on Windows.

**On main.** `window_frame::titlebar_on` asks for Rune's buttons (`has_controls()`, tested in
`windows_draws_its_own_title_band`). Scenes on another host draw a stand-in with the same metrics,
`window_frame::stand_in_caption` (inert, three 46-pt cells at the band's top right), because Rune
draws the real ones only in a Windows window. `windows.rs`' `held` treats a window Snap placed in a
zone as held, so a pop-out's fit doesn't fight Snap (#2025).

**Remains** (#2017). A check on a Windows 11 machine that Snap Layouts appear over maximize, that
double click and Alt+Space work, and that every edge resizes; then a `windows-main` capture from
that machine beside the scene.

## 3. Menus

**Decision.** Menus live in the window, after the toggles at the leading end of the stage's band,
as File Explorer and Windows Terminal keep theirs in the window. When the stage is too narrow, the
titles fold into one menu button.

| Menu | Items |
|---|---|
| File | New device, Settings (Ctrl+,), Exit |
| View | The panes (Ctrl+Shift and the macOS letter), Frame rate, Tabs layout, Full screen (F11) |
| Device | The device menu's actions for the selected device |
| Help | Documentation, About |

F10, or Alt pressed and released alone, focuses the bar with access keys underlined; Alt+letter
opens a menu; arrows, Return, letters and Escape work inside. A pop-out's band carries one menu,
View: Pop back in and Frame rate.

**Rejected.** A menu row below the band (another 28-32 pt of every window); only a menu button
(hides what the app can do); Rune's native Win32 menu bar (anomalyco/rune#3168), which attaches only
to standard-frame windows and so not to any simee window.

**On main.**

- `menubar.rs`: the bar, built every frame from the same `panes::MenuEntry` items macOS installs
  (`panes::menu`, `panes::app_menu`) plus New Device, Exit, Full Screen, `device_menu::entries` and
  Help, so checked and enabled states follow the panes. Rune's `El::on_menu_bar_key` takes Alt alone,
  F10 and Alt+letter (never AltGr, which is Ctrl+Alt; anomalyco/rune#3877, #2007), underlines follow
  Windows' "Underline access keys", and `on_key` handles the arrows while a title has focus; `compact` folds the titles below
  `COMPACT_BELOW` (640 pt of stage). Not drawn on macOS or Linux, nor in the grid layout.
- macOS's menu bar is unchanged (`panes.rs`, `sync_menu`).

**Remains.**

- The pop-out's View menu in its band (`popout::menu`; `menubar.rs` says so). Owner: #2018.
- The grid layout has no bar yet (its band has no room). Owner: #2018.
- Casing: the items are title case ("Hide Device List", "Frame Rate"), macOS's. See
  [Terminology](#10-terminology). Owner: #2016.

Guidance: [Menus and context menus](https://learn.microsoft.com/en-us/windows/apps/design/controls/menus-and-context-menus),
[Access keys](https://learn.microsoft.com/en-us/windows/apps/design/input/access-keys).

## 4. Type and icons

**Decision: type.** UI text is Segoe UI Variable, with Segoe UI on Windows 10; mono text is
Cascadia Mono, then Consolas. No Segoe font is bundled (Microsoft doesn't license them for
redistribution). The Fluent ramp replaces Rune's sizes:

| Rune (`rune::tok::type_`) | Windows look | Used for |
|---|---|---|
| `BODY` 13 / 400 | Body 14 / 400, line 20 | List rows, fields, pane text |
| `LABEL` 12 / 500 | Caption 12 / 400, line 16 | Toolbar labels, hints, badges |
| `SECTION` 11.5 / 600 | Body Strong 14 / 600, line 20 | Section headers |
| `TITLE` 13 / 600 | Body Strong 14 / 600, line 20 | Pane titles |
| (none) | Subtitle 20 / 600, line 28 | Dialog titles, Settings groups |
| (none) | Title 28 / 600, line 36 | The Settings window's page title |
| `MONO_CAPTION` 12 / 500 | Cascadia Mono 12 / 400, line 16 | Mono labels |

**Default (owner to confirm):** scenes use Selawik (Microsoft's OFL-licensed, metrics-compatible
stand-in for Segoe UI) in test and `tooling` builds only, so scene text has Segoe UI's widths on
every host; the shipped build never carries it.

**Decision: icons.** The Fluent UI System Icons SVGs (MIT), bundled, on every host, Windows
included: Regular weight, Filled for a toggled-on state. Not the Segoe Fluent Icons font: it can't
be shipped, isn't on Windows Server CI images, and Windows 10 has a different font, so scenes and
users' machines would differ. Glyphs simee draws itself (the mark, device outlines, the cube, the
caption stand-ins) stay.

**On main.**

- `type_ramp.rs`: `apply` sets the sans slot to `Segoe UI Variable, Segoe UI` (Selawik in test and
  `tooling` builds, from `desktop/assets/fonts/selawik/` with its license) and the mono slot to
  Rune's system mono; `BODY`, `LABEL`, `TITLE`, `MONO_CAPTION` and `body()`, `label()`, `title()`,
  `mono_caption()` are the ramp.
- Only `settings_window.rs` and `menubar.rs` read the ramp; 37 other files in `desktop/src/` still
  read `rune::tok::type_`, so most text in the Windows look is Segoe-metric at macOS's sizes.
- `icons.rs`: one `fluent!` table maps each icon to its file in `desktop/assets/icons/fluent/`
  (76 SVGs, the MIT license beside them), installed through Rune's icon swap; tests fail for an
  icon with no entry and for a file no entry uses.

**Remains** (#2020).

- Move the remaining `type_::` call sites to `type_ramp`, file by file, and add `SECTION`,
  Subtitle and Title to the ramp as callers need them.
- Filled variants for toggled-on states where the table has none.
- A license notice for the Fluent icons and Selawik in the release's third-party notices.

Guidance: [Typography](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/typography),
[Iconography](https://learn.microsoft.com/en-us/windows/apps/design/style/iconography/overview).

## 5. Materials and theme

**Decision.**

- **Mica** on the main window and Settings. Rune applies it through `DWMWA_SYSTEMBACKDROP_TYPE` on
  Windows 11 22H2 and later, on a transparent window with the DX12 DirectComposition swap chain
  and a hardware adapter (`rune/src/platform/win32/backdrop.rs`); anywhere else it keeps no
  backdrop and simee draws the solid base color.
- **Pop-outs: no backdrop, the solid base color.** **Default (owner to confirm):** a pop-out is
  mostly the device's opaque screen, Windows draws Mica only in the foreground window, and a farm
  with many pop-outs keeps each on the plain swap chain.
- **Layers.** The title band and the device list sit on Mica; the stage and inspector on the
  content layer (`LayerFillColorDefault`); dense text on the opaque base; the device screen always
  opaque.
- **Light and dark** follow the system. **Accent** on primary buttons, list selection, checked
  toggles, the active pane toggle, links and progress; never on focus visuals, device state colors
  or the simee mark.
- **Contrast themes** and **transparency effects off**: no backdrop; under a contrast theme, the
  system's colors only, with the accent as `highlight`.

The colors are WinUI's theme resources (`SolidBackgroundFillColorBase` `#F3F3F3` / `#202020`,
`LayerFillColorDefault` `#FFFFFF80` / `#3A3A3A4C`, `TextFillColorPrimary` `#000000E4` / `#FFFFFF`
and the rest), recorded once in code, below.

**Rejected.** Mica Alt (for tabbed title bars); Acrylic (for transient surfaces); the macOS theme on
Windows; a layer under the whole window.

**On main** (#2019, closed; #2005, closed).

- `host_look.rs`: `neutrals` is the full WinUI table, light and dark; `HostLook::theme` maps it onto
  Rune's `Theme`, or a contrast theme's system colors; `accent` is Rune's `Cx::accent()` when it is
  the user's (Rune reads `UISettings` since anomalyco/rune#3875) and Windows 11's default
  (`#005FB8` light, `#60CDFF` dark) where Rune reports its fallback; `window_fill`, `list_fill`
  and `content_fill` are the layers.
- `configure` requests Mica and the transparent window for the main window (`main.rs`); Settings
  does the same (`settings_window::spec`). `follow_system` (called from `main.rs`' poll) keeps
  `State::dark` on the system's scheme on a Windows build.
- Reduced motion: `panes.rs` drops the panes' slide when `Cx::is_reduced_motion` is set.
- Tests: `the_windows_scenes_draw_the_windows_look`, `a_contrast_theme_draws_with_the_system_colors_only`,
  `the_windows_look_draws_with_the_accent_rune_reports`.

**Remains.**

- Pop-outs don't begin a `HostLook` frame (`popout.rs` calls `window_frame::begin_frame` only), so
  they draw the macOS theme and accent in the Windows look (visible in `windows-popout`). Owner:
  #2025 (pop-outs), with #2019's code.
- On a Windows 11 machine: Mica tinting with the wallpaper, a live light/dark switch, and idle CPU
  with Mica on, measured and recorded in `docs/benchmarks.md`. Owner: #2019's follow-up under #2027.

Guidance: [Mica](https://learn.microsoft.com/en-us/windows/apps/design/style/mica),
[Color](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/color),
[Contrast themes](https://learn.microsoft.com/en-us/windows/apps/design/accessibility/high-contrast-themes).

## 6. Dialogs, focus and controls

**Decision.**

- **Dialogs** are Fluent content dialogs: centered, 320 to 548 pt wide, Subtitle title, a smoke
  layer below the title band, buttons right-aligned in Windows order (primary first, Cancel last),
  Return on the default button, Escape cancels. A destructive confirmation makes Cancel the
  default.
- **Focus** shows as Windows' two-stroke rectangle (2 px in the primary text color outside 1 px in
  the base color), only after keyboard use.
- **Corner radii:** 4 px on controls, 8 px on flyouts, tooltips, dialogs and the window.
- **Context menus** open on a right click, Shift+F10 and the Menu key.
- **Scroll bars:** WinUI's thin bar that widens on hover, following "Always show scrollbars".
- **Tab order:** Tab and Shift+Tab through every control (`App::tab_visits_controls`), arrows in
  lists, trees, toolbars and tab strips.

**Rejected.** rune-kit's Windows scroll-bar preset (the common-controls 17-pt strip); AppKit's focus
ring; macOS button order.

**On main** (#2021, PR #2074).

- `palette.rs`: `dialog_buttons` reverses the buttons into Windows order and puts Return on the
  default button (and the focused one) whenever `host_look::windows_controls()`; `alert` uses it.
- `host_look.rs`: `focus_visual` and `apply_focus_visual`, a 2-pt outer stroke in the text color 1
  pt outside the control (the gap stands in for the inner stroke); main window and Settings apply
  it.
- `device_menu.rs`: Shift+F10 and the Menu key open a focused device row's menu, as a right click
  does. The menu is simee's own in-window card, not a native pop-up; only the screenshot preview
  uses Rune's native `popup_menu` (`shot_preview.rs`).
- `palette.rs`: `dialog_layer` puts the tool's, the device menu's, the quit and the admission
  confirmations in a content dialog under the Windows controls: centered below the title band over
  the smoke layer, buttons at 4-pt corners (`host_look::control_radius`), the primary in Windows'
  accent (`host_look::dialog_accent`); macOS keeps its sheets. All of it switches on
  `windows_controls()` (the Windows look or a Windows frame), so a Windows frame drawn in the macOS
  look is still a whole Windows dialog (#2401). Destructive confirmations make Cancel the default.
- `a11y_audit.rs` walks every scene under the Windows host for UI Automation names and roles
  (#2026).

**Remains** (#2021).

- Radii elsewhere are Rune's (`radius::SM` 6, `radius::LG` 12): only dialogs (8) and their
  buttons (4) follow Windows'.
- The focus rectangle's 1-pt inner stroke is a gap: Rune's ring draws one stroke
  (`Cx::focus_ring(width, offset, color)`); a second, inner color needs Rune.
- The desktop draws no scroll bars of its own, so the thin bar and "Always show scrollbars" (which
  Rune reads at the pin through `UISettings::AutoHideScrollBars`, anomalyco/rune#3876) wait for a
  pane that draws them. Owner: #2006 for the preference, #2021 for the style.
- Context menus for tabs and the stage. The Logs, Network and Recordings rows have theirs
  (`row_menu.rs`: right-click, Shift+F10 or the Menu key on a focused row, as in-window cards like
  the device menu's); the module is declared from `device_menu.rs` until `main.rs` can take its
  `mod row_menu;`. Scripted keyboard navigation tests in every pane (Logs, Network and Recordings
  rows have theirs for the menu keys).
- Tooltips after Windows' 400-ms hover time.

Guidance: [Geometry](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/geometry),
[Focus visuals](https://learn.microsoft.com/en-us/windows/apps/design/input/guidelines-for-visualfeedback),
[Dialogs](https://learn.microsoft.com/en-us/windows/apps/design/controls/dialogs-and-flyouts/dialogs).

## 7. Keyboard

**Decision.** Every shortcut uses Ctrl where macOS uses ⌘, and no shortcut on Windows uses
Ctrl+Alt with a letter, digit or arrow: AltGr arrives as Ctrl+Alt, so Ctrl+Alt+L would compete with
typing ł on a Polish layout and Ctrl+Alt+E with € on most European ones. Labels spell chords in
words (`Ctrl+Shift+P`).

| Action | macOS | Windows |
|---|---|---|
| Sidebar, Inspector, Logs, Network, Frame rate, Tabs layout | ⌘⌥S, ⌘⌥I, ⌘⌥L, ⌘⌥N, ⌘⌥F, ⌘⌥T | Ctrl+Shift and the same letter |
| Resources | ⌘⌥R | Ctrl+Shift+U (Ctrl+Shift+R is Record) |
| A sidebar pane by position | ⌘⌥1 to ⌘⌥9 | Alt+1 to Alt+9 |
| Close the focused split pane | ⌘⌥W | Ctrl+Shift+W |
| Focus a split pane by direction | ⌘⌥ and an arrow | Alt and an arrow |
| Settings | ⌘, | Ctrl+, |
| Exit | ⌘Q | Alt+F4 |

**Default (owner to confirm):** the pane toggles keep their macOS letters under Ctrl+Shift rather
than Ctrl+Shift+1 to 7 (which types symbols on AZERTY before Ctrl applies).

**On main** (#2015, PR #2039). `shortcut_label.rs` spells each shortcut once in Rune's chord syntax
and matches and draws it for the host: glyphs on macOS, words on Windows, with the Windows chords
above; a test fails on a macOS glyph in a string literal or a Windows-rendered label. Rune reports
⌘ as Ctrl off macOS.

**Remains** (#2015). Labels follow the build, not the look, so Windows-look scenes rendered on a Mac
show glyphs ([How the look is chosen](#how-the-look-is-chosen)); F1 for Help and Ctrl+Tab between
tabs in the tabs layout.

Guidance: [Keyboard accelerators](https://learn.microsoft.com/en-us/windows/apps/design/input/keyboard-accelerators).

## 8. Text scale

**Decision.** Text follows Settings > Accessibility > Text size, and the layout holds at 150% and
225%: toolbar labels give way to icons, panes scroll, nothing clips.

**On main** (#2020). Rune reads `UISettings.TextScaleFactor` and rereads it on `WM_SETTINGCHANGE`
(`Cx::system_text_scale`; `RUNE_TEXT_SCALE=1.5` forces one headless). Under the Windows look the
main window, pop-outs and Settings call `Cx::zoom` with it (`host_look::text_zoom`, 1.0 to 2.25),
so the whole window scales with the text: a label never outgrows its button or row, and at 225% a
window too narrow for the panes collapses them to the stage with its message and the rail, as it
does narrow. This is not Windows' text-only scaling (icons and rows grow too): simee sizes both from
one grid. Scenes `windows-text-150` and `windows-text-225`.

**Remains.** At 225% in the default 1340-pt window the right rail's tabs run past the bottom edge
instead of scrolling, and at 150% a long device name or search hint is ellipsized rather than the
row growing; neither checked on a Windows machine.

Guidance: [Text scaling](https://learn.microsoft.com/en-us/windows/apps/design/input/text-scaling).

## 9. Pop-outs and multi-monitor

**Decision.** A pop-out is a Windows window like the main one: the title band with caption buttons,
its own title (the device's name, for the taskbar and Alt+Tab), no backdrop (see
[Materials](#5-materials-and-theme)), placed on the monitor it was on, inside the work area,
respecting Snap and each monitor's DPI.

**On main.**

- `popout.rs`: pop-outs open through `window_frame::apply` and begin their frame with
  `window_frame::begin_frame`, so the band keeps clear of the caption buttons; scene
  `windows-popout`.
- `windows.rs` (#2025, PR #2063): `reopen` and `open_under` place a window on the monitors there
  are now through `sim_core::window_place` (inside the work area, on the monitor it overlaps
  most); `held` leaves a maximized, full-screen or snapped window at its size; `popout_title` names
  the device.

**Remains** (#2025). The pop-out's look (theme and accent, above); per-monitor DPI changes when a
pop-out moves between monitors at different scales, checked on hardware; the pop-out's View menu
(#2018).

## 10. Terminology

**Decision.** One table of host words. On Windows: File Explorer (not Finder), Exit (not Quit), the
Recycle Bin, Settings, Ctrl / Alt / Enter, Backspace, Properties where there is an info view,
taskbar, Settings > Privacy & security > Camera. **Default (owner to confirm):** one casing for
menus and buttons on every host, sentence case, rather than a per-host table.

**On main** (#2016, PRs #2029, #2037, #2075). `host_terms.rs`: `Terms` per host (files, quit,
trash), "Show in File Explorer" with the file selected, the camera privacy page
(`ms-settings:privacy-webcam`); a test fails on Finder, Quit, Trash or Preferences in a Windows
string.

**Remains** (#2016). Words follow the build, not the look, so a Windows-look scene on a Mac says
"Show in Finder" (`windows-context-menu`); the macOS title-case labels ("Hide Device List", "Frame
Rate", "Pop Back In") are still title case on every host.

Guidance: [Writing style](https://learn.microsoft.com/en-us/windows/apps/design/style/writing-style).

## 11. Shell

**Decision.** A taskbar icon and identity, a jump list (New device, recent devices), no tray icon,
no toast notifications or taskbar progress (macOS posts none).

**On main** (#2011, PR #2036). `build.rs` embeds `simee.ico`, version resources and a manifest
(per-monitor-v2 DPI, Common Controls 6, UTF-8, long paths); `main.rs` sets the window icon with
`rune::set_app_icon`. The release zip and the msi carry `simee-desktop.exe` (#2013).

**Remains.** The jump list (`rune::set_jump_list`), owner #2016; the Start menu shortcut and Scoop
entry, owner #2013.

Guidance: [Taskbar extensions](https://learn.microsoft.com/en-us/windows/win32/shell/taskbar-extensions).

## Scenes

The scenes are headless renders of the real view under the Windows look, committed in
[`desktop-windows/`](desktop-windows/). Render them from `desktop/`:

```bash
cargo build --bin simee-desktop
for s in windows-main windows-main-light windows-popout windows-settings windows-menu-open \
         windows-context-menu windows-dialog windows-high-contrast windows-text-150 windows-text-225 \
         $(./target/debug/simee-desktop --list-scenes | grep '^windows-pane-'); do
  SIMEE_LOOK=windows ./target/debug/simee-desktop --snap ../docs/design/desktop-windows/$s.png --scene $s
done
```

`SIMEE_LOOK=windows` installs the Fluent icons and Selawik; the scene sets the look's colors and
Windows' frame. On Linux add Mesa's lavapipe (`VK_ICD_FILENAMES`, as in
[desktop-layouts.md](desktop-layouts.md)). The scenes are defined in `host_look.rs` (`SCENES`) and
`popout.rs` (`windows-popout`); `cd desktop && cargo test host_look` checks each draws its subject.

What a headless render can't show: Mica (no DWM headless, so every scene shows the solid base),
Rune's real caption buttons (`window_frame::stand_in_caption` draws them), and the 48-pt band
(`panes::TITLE_H` is the build's, 40 pt off Windows). The images below were rendered on a Mac,
where the labels and words still follow macOS ([How the look is chosen](#how-the-look-is-chosen)).

| Scene | Shows | Gaps it shows |
|---|---|---|
| `windows-main` ![](desktop-windows/windows-main.png) | Dark, the rail layout: toggles, File/View/Device/Help, the toolbar, stand-in caption buttons; list on the base, stage and inspector on the layer; Fluent icons, Selawik | ⌘ in labels |
| `windows-main-light` ![](desktop-windows/windows-main-light.png) | The same in light, the default accent on the selection and the Tools tab | |
| `windows-popout` ![](desktop-windows/windows-popout.png) | A Pixel popped out: device name, toolbar ending before the caption buttons | macOS theme; no View menu |
| `windows-settings` ![](desktop-windows/windows-settings.png) | Settings' General page with the Fluent ramp, over the main window (headless Settings draws inline); the narrow stage's menu button | ⌘ in hints; the native window's band shows only on Windows |
| `windows-menu-open` ![](desktop-windows/windows-menu-open.png) | View opened from the keyboard: access keys underlined, F11 for Full Screen | ⌘⌥ in shortcuts; title case |
| `windows-context-menu` ![](desktop-windows/windows-context-menu.png) | A device row's menu (right click, Shift+F10, Menu key) | "Show in Finder"; simee's card, not a native menu |
| `windows-dialog` ![](desktop-windows/windows-dialog.png) | Delete's confirmation: a centered content dialog over the smoke layer, buttons in Windows order, Cancel the default | |
| `windows-high-contrast` ![](desktop-windows/windows-high-contrast.png) | A high-contrast black theme's system colors, no backdrop | |

Also `windows-text-150` and `windows-text-225` (the main window at those text sizes, in the same
loop) and one `windows-pane-<name>` per inspector pane and page (`tools`, `logs`, `network`,
`storage`, `processes`, `preferences`, `database`, `certificates`, `memory`, `camera`, `tooling`,
`recordings`, `performance`, `camera-sources`, `events`, `storyboard`), dark, iOS device. Rendering
one twice gives identical bytes on a host; across hosts it is the same except mono text (Logs,
Network), which draws the host's system mono because Cascadia Mono is bundled only for takes. Not
yet compared across macOS, Linux and Windows CI.

Not yet scenes: `windows-focus` (focus rectangles, `Cx::force_focus_rings`) and `windows-narrow`
(the menu button in a narrow main window).

## Rune gaps

| Gap | Upstream | State at the pin | What simee does |
|---|---|---|---|
| #2005: Windows accent | anomalyco/rune#3875 | Fixed | `Cx::accent()`; Windows' default where Rune reports its fallback |
| #2006: "Always show scrollbars" | anomalyco/rune#3876 | Rune reads it | Nothing to read it yet: the panes draw no scroll bars |
| #2007: `Menubar` keyboard model | anomalyco/rune#3877 | Fixed in the pin (b8dc90cf) | `menubar.rs` uses `El::on_menu_bar_key`; the shim is gone |
| Native menu bar skips custom-titlebar windows | anomalyco/rune#3168 | By design | Draws its own bar in the band |
| Caption buttons draw only in a Windows window | (not filed) | | `stand_in_caption` in scenes |
| One-stroke focus ring | (not filed) | | 2-pt ring 1 pt out; the gap stands in for the inner stroke |

## Remaining work

By owning issue; each item is in its section above.

- **#2015:** labels follow the look in emulated scenes; F1, Ctrl+Tab.
- **#2016:** words follow the look in emulated scenes; sentence case; the jump list.
- **#2017:** a Windows 11 check of Snap Layouts, double click, Alt+Space, resizing, inactive
  dimming (main, pop-out and Settings), the app icon and a maximized band.
- **#2018:** the pop-out's View menu; a bar in the grid layout.
- **#2019 follow-up:** Mica, live light/dark and idle CPU checked on a Windows 11 machine.
- **#2020:** the ramp everywhere (37 files on `type_`); fold `type_ramp::windows_look` into
  `host_look::Look`; Filled icons for toggled states; notices for Fluent icons and Selawik; text
  scale at 150% and 225%.
- **#2021:** 4 and 8-px radii beyond dialogs; the focus rectangle's inner stroke (Rune); context menus beyond device rows; keyboard navigation scripts per pane; tooltips;
  scroll bars once a pane draws them.
- **#2025:** the pop-out's theme and accent; per-monitor DPI moves on hardware.
- **#2013:** the Start menu shortcut and Scoop.

## Owner decisions

Each has a default this design takes until the owner says otherwise:

1. Title band height: 48 pt (Windows' tall title bar) rather than macOS's 40.
2. Pop-outs: no backdrop rather than Mica.
3. Scenes: Selawik in test and `tooling` builds for Segoe UI's metrics rather than Inter.
4. Pane toggles: Ctrl+Shift with the macOS letters (Resources on U) rather than Ctrl+Shift+digit.
5. Casing: sentence case for menus and buttons on every host rather than a per-host casing table.
