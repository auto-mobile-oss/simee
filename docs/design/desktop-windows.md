# The desktop on Windows 11

The design for #2008 (part of the epic #2027): how simee's desktop looks and behaves on Windows 11,
so it reads as a Windows app and not a macOS port. Each section makes one decision, says why, names
the alternatives it rejected, the Rune API it uses (or the Rune gap it waits on) and the issue that
implements it. Decisions that belong to the owner carry **Default (owner to confirm)**; they are
listed together in [Owner decisions](#owner-decisions).

The source pointers are `main` at `edf9aa6`. Rune pointers are the pinned rev, `3592b1e`
(`desktop/Cargo.toml`), under `crates/` of the Rune checkout, unless they say Rune `dev`
(`c3a8473`, 2026-12-05). The Microsoft guidance is the Windows app design pages on
learn.microsoft.com, linked in each section.

## What changes, in one table

| Area | macOS today | Windows 11 | Issue |
|---|---|---|---|
| Frame | Traffic lights in a 40-pt band (`desktop/src/panes.rs:123-137`) | One 48-pt custom title band: icon, menus, toolbar, caption buttons on the right | #2017 |
| Backdrop | Opaque theme (`desktop/src/view.rs:24`) | Mica on the main and Settings windows; content on a layer; solid on pop-outs | #2019 |
| Color | `rune::tok::theme(dark)` | Fluent neutrals, the user's accent, light and dark from the system, contrast themes | #2019 |
| Type | Inter, 13-pt body (`rune-core/src/tok.rs:136-143`) | Segoe UI Variable, the Fluent ramp (14-pt body), Cascadia Mono | #2020 |
| Icons | 24-pt stroke SVGs (`desktop/src/icons.rs:1-12`) | Fluent UI System Icons SVGs, bundled, on every host | #2020 |
| Menus | macOS menu bar (`desktop/src/panes.rs:850-950`) | File, View, Device, Help in the title band; F10 and Alt | #2018 |
| Controls | 6 and 8-pt radii, AppKit focus ring | 4 and 8-pt radii, two-stroke focus rectangle, content dialogs, native context menus | #2021 |
| Keyboard | ⌘ and ⌘⌥ chords, glyph labels | Ctrl, no Ctrl+Alt+key anywhere, labels say `Ctrl+Shift+P` | #2015 |
| Words | Finder, Quit | File Explorer, Exit (`desktop/src/host_terms.rs`, landed in #2029) | #2016 |
| Shell | Dock | Taskbar icon, a jump list, no tray icon, no toasts | #2016, #2011 |

## How the look is chosen

The window draws in one of two looks: macOS (today's) and Windows. A Windows build uses the
Windows look; a macOS or Linux build uses today's. `SIMEE_LOOK=windows` (and `--look windows`)
picks the Windows look on any host, so headless scenes render it on macOS and Linux CI.

- The look is a runtime value, not a `cfg!`. Two things in the tree decide by `cfg!` today and must
  read it instead: `host_terms::HOST` (`desktop/src/host_terms.rs:16`) and Rune's
  `Shortcut::menu_keycaps` (`rune/src/shortcuts/keys.rs:97-103`), whose modifier names come from
  `cfg!(target_os = "macos")` (`rune/src/input/key_table.rs:221-224`). simee renders shortcut
  labels itself from the look (see [Keyboard](#7-keyboard)).
- The code type is `HostLook` in a new `desktop/src/host_look.rs`. `desktop/src/look.rs` already
  means the 3D view's case and environment panel (#1471), so the new module does not reuse that
  name.
- Pure parts (chord spelling, the terminology table, the shortcut table) are data with unit tests,
  as AGENTS.md asks of pure logic; window-only parts stay in `desktop/`.
- What only Windows can show (Mica, Rune's caption buttons, native menus) is drawn in scenes as a
  stand-in with the same metrics. Each stand-in is named in [Scenes](#scenes).

## 1. Window frame

**Decision.** Every simee window on Windows uses Rune's custom title bar (`App::titlebar`,
`rune/src/app/options.rs:110`; `Titlebar`, `rune/src/window/titlebar.rs:45`). simee's existing top
area becomes the title band:

- **Left:** the app icon (16 px, 16 pt from the edge), then the menu bar (see [Menus](#5-menus)).
- **Middle:** the panes' toggles and the stage toolbar, as on macOS.
- **Right:** Rune's minimize, maximize and close buttons, 46 pt wide each
  (`Titlebar::CAPTION_BUTTON_WIDTH`, `rune/src/window/titlebar.rs:52`), drawn as Windows 11 draws
  them: a 10-px symbol, hover and press washes, close in Windows' red `#E81123`
  (`rune/src/window/titlebar/caption.rs:1-25`). Hovering maximize shows Snap Layouts, because Rune
  answers that button's hit test as `HTMAXBUTTON` (`rune/src/platform/win32/frame.rs:13-21`).
- **Height:** 48 pt, Windows' tall title bar for a band with interactive content, in place of
  macOS's 40. **Default (owner to confirm):** 48 pt follows Microsoft's guidance; 40 pt keeps the
  macOS density and the current layout constants (`TITLE_H`, `desktop/src/panes.rs:127`), at the
  cost of a band that is tighter than other Windows apps' around the menu bar.
- **Drag:** the band's empty parts are `.window_drag()` regions, as on macOS. `drag_band`
  (`desktop/src/panes.rs:579-586`) applies them on Windows too. Rune reports those regions as
  `HTCAPTION` (`rune/src/platform/win32/frame.rs:60-63`), so a press drags, a double click
  maximizes, and a right click opens the window menu (`rune/src/window/titlebar.rs:25-29`).
  Controls in the band keep their presses.
- **Window behavior kept:** resize from every edge, Aero Snap, Alt+Space and the window
  animations, because the frame keeps the window's standard styles
  (`rune/src/platform/win32/frame.rs:1-11`). Windows 11 rounds the window's corners (8 px) itself.
- **Inactive windows:** the band's text and the caption symbols dim to the tertiary text color
  (`Cx::caption_color`, `rune/src/runtime/cx.rs:546`), as Windows' own title bars do.
- **The traffic-light inset** (`TRAFFIC_LIGHTS`, `desktop/src/panes.rs:131`) is zero in the
  Windows look. `Cx::chrome_insets` (`rune/src/runtime/cx.rs:299`) gives the trailing inset the
  caption buttons take.

**Per window.**

| Window | Band contents |
|---|---|
| Main | Icon, menu bar, panes' toggles, stage toolbar, caption buttons |
| Pop-out (`desktop/src/popout.rs`) | Icon, a one-menu bar (View), the device's name, its toolbar, caption buttons |
| Settings (`desktop/src/settings_window.rs`) | Icon and the title "Settings", caption buttons; no menu bar, as Windows' Settings app |
| New device window | Icon and the title, close only (no minimize or maximize box, so Rune gives no hit for them) |

Sheets (the admission sheet, New device) become content dialogs (see [Controls](#6-controls)). The
smoke layer covers the window below the band; the band stays draggable and the caption buttons keep
working, which is what `admission.rs` and `new_device.rs` already test on macOS.

**Rejected.**

- *The native title bar with simee's band below it* (today's "Linux and Windows keep their native
  frame", `desktop/src/panes.rs:136`): two bands, 32 pt lost in every window, and it reads as a port.
- *A borderless window with simee's own caption buttons* (`Titlebar::controls(false)`,
  `rune/src/window/titlebar.rs:67-78`): loses nothing functional, but Snap Layouts only appear over
  a real `HTMAXBUTTON`, and Rune's buttons already match Windows 11's.
- *The window title text in the main window's band:* the toolbar already names the device, and the
  band has no room for both. The title is still set on the window, for the taskbar, Alt+Tab and
  UI Automation.

Guidance: [Title bar](https://learn.microsoft.com/en-us/windows/apps/design/basics/titlebar-design).
Implements: #2017.

## 2. Backdrop and color

**Decision.**

- **Mica** on the main window and the Settings window (`App::window_backdrop(WindowBackdrop::Mica)`,
  `rune/src/app/options.rs:366`; `rune/src/window/backdrop.rs:105-125`). Rune applies it through
  `DWMWA_SYSTEMBACKDROP_TYPE` on Windows 11 22H2 (build 22621) and later, only on a transparent
  window with the DX12 DirectComposition swap chain, premultiplied alpha and a hardware adapter
  (`rune/src/platform/win32/backdrop.rs:17`, `:46-55`). Anywhere else it clears to an opaque
  fallback (`:118-128`), so Windows 10, older Windows 11, WARP and the CPU painter get the solid
  base color with no code in simee.
- **Pop-outs: no backdrop, solid base color.** **Default (owner to confirm):** a pop-out is mostly
  the device's opaque screen under a short band; Windows draws Mica only in the foreground window
  (`rune/src/window/backdrop.rs:128-140`), so it buys little; and a farm with many pop-outs keeps
  each on the plain swap chain. The alternative is Mica, matching the main window.
- **Layers.** The title band and the device list sit directly on Mica. The stage and the inspector
  sit on the content layer (`LayerFillColorDefault`) with an 8-px radius at its top-left corner, as
  Settings and File Explorer draw their content. Dense text (Logs, Network, Database grids) sits on
  the opaque solid base, so wallpaper never tints it. The device screen is always opaque.
- **Light and dark follow the system.** Rune follows the system scheme unless the app forces one
  (`App::color_scheme`, `rune/src/app/options.rs:321`) and themes native menus to match
  (`rune/src/platform/win32/dark_mode.rs:1-5`). An in-app appearance override, if simee keeps one,
  applies on Windows the same way.
- **Accent.** Used for: primary buttons, the selection pill in lists, checked toggles and check
  boxes, the active pane toggle, links, and progress. Not used for: the title band, focus visuals
  (they are black and white on Windows), device state colors, and the simee mark (its emerald stays,
  `docs/design/brand.md`). The view reads it from `Cx::accent()` (`rune/src/runtime/cx.rs:629`).
- **Contrast themes.** When `Cx::system_contrast()` is `Some` (`rune/src/runtime/cx.rs:672`;
  `SystemContrast`, `rune/src/platform/preferences.rs:587-608`), simee requests no backdrop and
  paints with the system's eight colors only: window, text, highlight, highlight text, disabled,
  button face and text, link. The accent becomes `highlight`. The device screen is left as the device
  draws it.
- **Transparency effects off** (Settings > Personalization > Colors): Rune reads it
  (`rune/src/platform/preferences.rs:540-582`); simee then requests no backdrop.

**Colors.** WinUI's theme resources, in sRGB with alpha, as Rune blends on Windows (sRGB blending
is the default, `rune/src/app/options.rs:6-13`, `rune-core/src/tok.rs:147`). #2019 checks each
against a Windows 11 machine and corrects this table if one differs.

| Role (WinUI name) | Light | Dark |
|---|---|---|
| Base, and Mica's fallback (`SolidBackgroundFillColorBase`) | `#F3F3F3` | `#202020` |
| Content layer (`LayerFillColorDefault`) | `#FFFFFF80` | `#3A3A3A4C` |
| Card (`CardBackgroundFillColorDefault`) | `#FFFFFFB3` | `#FFFFFF0D` |
| Control (`ControlFillColorDefault`) | `#FFFFFFB3` | `#FFFFFF0F` |
| Subtle hover (`SubtleFillColorSecondary`) | `#00000009` | `#FFFFFF0F` |
| Subtle pressed (`SubtleFillColorTertiary`) | `#00000006` | `#FFFFFF0A` |
| Stroke and divider (`ControlStrokeColorDefault`, `DividerStrokeColorDefault`) | `#0000000F` | `#FFFFFF12` |
| Primary text (`TextFillColorPrimary`) | `#000000E4` | `#FFFFFF` |
| Secondary text (`TextFillColorSecondary`) | `#0000009E` | `#FFFFFFC5` |
| Tertiary text (`TextFillColorTertiary`) | `#00000072` | `#FFFFFF87` |
| Disabled text (`TextFillColorDisabled`) | `#0000005C` | `#FFFFFF5D` |
| Dialog smoke (`SmokeFillColorDefault`) | `#0000004D` | `#0000004D` |
| Accent fill, default accent (`AccentFillColorDefault`) | `#005FB8` | `#60CDFF` |
| Text on accent (`TextOnAccentFillColorPrimary`) | `#FFFFFF` | `#000000` |

**Rune gap #2005** (anomalyco/rune#3875, fixed at the pin). On Windows `system_accent()` and
`Cx::accent()` read the user's accent from `UISettings`, mapped as WinUI maps it (the accent fill
row above: `AccentDark1` on light, `AccentLight2` on dark), and follow changes live. Where Rune
still reports its fallback, macOS's blue (headless runs, the Windows look emulated on another
host, a Windows without `UISettings`), the Windows look draws Windows 11's default accent,
`#0078D4`, with the same mapping (`desktop/src/host_look.rs`). Rune's Windows focus color stays
the accent at 50%, so the Windows look keeps its own focus visual rather than `Cx::focus_color()`.

**Rejected.**

- *Mica Alt on the main window:* meant for tabbed title bars. The tabs layout (#1352) puts its tabs
  below the band, not in it.
- *Acrylic:* for transient surfaces (flyouts), not long-lived windows.
- *simee's macOS theme on Windows:* the washes in `desktop/src/panes.rs:144-150` were measured on a
  macOS sidebar and read as foreign over Mica.
- *The layer under the whole window:* the device list on bare Mica is what separates navigation
  from content in Windows 11 apps.

Guidance: [Mica](https://learn.microsoft.com/en-us/windows/apps/design/style/mica),
[Materials](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/materials),
[Color](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/color),
[Contrast themes](https://learn.microsoft.com/en-us/windows/apps/design/accessibility/high-contrast-themes).
Implements: #2019.

## 3. Type

**Decision.** UI text is Segoe UI Variable, with Segoe UI where it is missing (Windows 10):
`Family::Named("Segoe UI Variable, Segoe UI")` (`rune-core/src/tok.rs:26-39`). Its optical sizes
(Small, Text, Display) come from the font's `opsz` axis, which Rune sets from the run's point size
by default (`OpticalSize::Auto`, `rune-core/src/tok.rs:42-48`). Logs, the Network grid, the
Database editor and every mono label use `Family::SystemMono`, which is Cascadia Mono, then
Consolas, on Windows (`rune-core/src/tok.rs:35-38`; `rune-text/src/fonts/system_fonts.rs:139`).
No Segoe font is bundled: Microsoft licenses them for designing and testing Windows software, not
for redistribution.

simee's sizes map onto the Fluent ramp. Fluent sizes are effective pixels, which are Rune points on
Windows (96-DPI points), so the numbers carry over.

| simee today (`rune-core/src/tok.rs:136-143`) | Windows look (Fluent ramp) | Used for |
|---|---|---|
| `BODY` 13 / 400 | Body 14 / 400, line 20 | List rows, fields, pane text |
| `LABEL` 12 / 500 | Caption 12 / 400, line 16 | Toolbar labels, hints, badges |
| `SECTION` 11.5 / 600 | Body Strong 14 / 600, line 20 | Section headers in panes and Settings |
| `TITLE` 13 / 600 | Body Strong 14 / 600, line 20 | Pane titles |
| (none) | Subtitle 20 / 600, line 28 | Dialog titles, Settings group titles |
| (none) | Title 28 / 600, line 36 | The Settings window's page title |
| `MONO_CAPTION` 12 / 500 | Cascadia Mono 12 / 400, line 16 | Mono labels |

Fluent's ramp has no medium (500) weight, so the 500s become 400. Line heights are set explicitly,
since Rune's default is 1.25 times the size (`rune-core/src/tok.rs:131-133`) and Fluent's is
taller at 14.

Text size follows Settings > Accessibility > Text size: Rune reads `TextScaleFactor` and rereads it
on `WM_SETTINGCHANGE` (`rune/src/platform/text_scale.rs:1-9`). The layout must hold at 150% and 225%:
toolbar labels give way to icons, panes scroll, nothing clips.

**Scenes.** Segoe UI Variable is not on macOS, Linux or Windows Server images, so a named family
falls back to Inter there (`rune-core/src/tok.rs:30-32`). **Default (owner to confirm):** scenes
register Selawik (Microsoft's open-source, OFL-licensed, metrics-compatible stand-in for Segoe UI,
[microsoft/Selawik](https://github.com/microsoft/Selawik)) in test and `tooling` builds only, so
scene text has Segoe UI's widths on every host; the shipped build never carries it. The
alternative is Inter in scenes, which keeps the repo free of another font but shows wider text than
Windows will.

**Rejected.** *Inter everywhere* (Rune's default sans): reads as a web app on Windows.
*Segoe UI only* (no Variable): Windows 11's own UI uses the variable face, whose optical sizes keep
12-pt captions legible.

Guidance: [Typography](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/typography).
Implements: #2020.

## 4. Icons

**Decision.** The Windows look uses the Fluent UI System Icons SVGs
([microsoft/fluentui-system-icons](https://github.com/microsoft/fluentui-system-icons), MIT),
bundled, on every host, Windows included. Regular weight at 20 px in toolbars and 16 px in menus and
dense rows; Filled for a toggled-on state (a shown pane, a pinned tool). Only the icons simee uses
are vendored, each with its upstream name, and the license goes in the notices file #2020 adds.
Glyphs simee draws itself stay its own: the mark (`docs/design/brand.md`) and the device outlines
(`sim_core::device_icons`).

The SVGs are `fill` paths on a 16 or 20 viewBox, where simee's are 24-pt `stroke` paths with
`currentColor` (`desktop/src/icons.rs:1-12`). The import rewrites each fill to `currentColor`, so
`.color()` tints them as it tints today's, and each becomes a `rune::Icon` with its own `view`. #2020
keeps one table from simee's icon name to the Fluent name, so a reviewer sees every mapping in one
place.

**Why not Segoe Fluent Icons.** It is the font Windows 11's shell draws its glyphs with, but:

- Its license covers designing and testing Windows software and doesn't allow shipping it, so
  macOS and Linux scenes could not render it, and Windows Server images (CI) don't have it (the
  issue reports this; #2010 confirms it on the runner).
- Windows 10 has Segoe MDL2 Assets instead, with different glyphs, so the font path needs a second
  fallback anyway.
- A runtime font and a bundled set would be two paths that differ in pixels between a scene and a
  user's machine.

The Fluent System Icons are the same design language as the font (Microsoft draws both), so a
Windows user doesn't see a mismatch next to the caption buttons, which Rune draws as strokes
(`rune/src/window/titlebar/caption.rs:1-3`).

**Rejected.** *The font at runtime with the SVGs as the scene and fallback set:* the reasons above.
*Keeping the SF-style set:* the clearest sign of a port in any screenshot.

Guidance: [Iconography](https://learn.microsoft.com/en-us/windows/apps/design/style/iconography/overview),
[Segoe Fluent Icons](https://learn.microsoft.com/en-us/windows/apps/design/style/segoe-fluent-icons-font).
Implements: #2020.

## 5. Menus

**Decision.** Menus live in the window, in a menu bar in the title band after the app icon, as
Visual Studio Code's custom title bar places its menus. When the band is too narrow for the menus
and the toolbar together, the menus collapse into one menu button (three lines) at the same place.

| Menu | Items (Windows shortcut) |
|---|---|
| File | New device…, Pop out (Ctrl+Shift+O), Settings (Ctrl+,), Exit |
| View | Sidebar, Inspector, Resources, Logs, Network, Frame rate, Tabs layout (see [Keyboard](#7-keyboard) for their chords), 3D view (Ctrl+3), Full screen (F11) |
| Device | The device menu's actions for the selected device (`desktop/src/device_menu.rs`): Boot, Shut down, Restart, Home, Lock, Screenshot (Ctrl+S), Rename, Duplicate, Show in File Explorer, Copy UDID, Delete |
| Help | Documentation (F1), Report an issue, About simee |

- The items come from the same `MenuEntry` data the macOS menu bar uses (`desktop/src/panes.rs:820-882`,
  `popout.rs:1491-1494`), so checked and enabled states follow `panes::sync_menu` on both hosts.
  macOS's app-menu Settings item becomes File > Settings; Quit becomes File > Exit.
- A pop-out's band carries one menu, View: Pop back in (Ctrl+Shift+O) and Frame rate.
- **Keyboard:** F10 and a press-and-release of Alt focus the bar with the first menu highlighted;
  Alt+F, Alt+V, Alt+D, Alt+H open a menu directly; access keys are underlined while Alt is held or
  the bar has keyboard focus; arrows move between and within menus; Esc steps back out.
- **Context menus** use Rune's native pop-up menus (see [Controls](#6-controls)).
- **Words:** Settings, not Preferences; Exit, not Quit; Show in File Explorer, not Finder. The table
  is `desktop/src/host_terms.rs` (#2029) and grows the rows in [Terminology](#8-terminology).

**Rune.** The pin has a native Win32 menu bar (anomalyco/rune#3168), but it attaches only to
standard-frame windows, and every simee window on Windows (main, pop-outs, Settings) draws Rune's
titlebar (#2017). So simee draws its own bar in the title band (`desktop/src/menubar.rs`) from the
same `MenuEntry` data macOS installs, and installs native menus on macOS only.

**Rune gap #2007** (anomalyco/rune#3877). `Menubar` has no Windows keyboard model: no Alt, F10 or
access keys, and Rune escapes `&` even in native menus. Until it does, #2018 binds F10 and
Alt+letter in the window's key handler, opens the matching menu through `Menubar`'s controlled
open state, and draws its own underlines, in code marked for removal when Rune ships the model.

**Rejected.**

- *A menu bar row below the title band,* as Notepad and Paint place theirs: costs another 28-32 pt
  of every window's height, which the device stage needs.
- *Only a menu button:* hides what the app can do; the bar is the discovery surface.
- *The native Win32 menu bar:* needs a native frame, which [section 1](#1-window-frame) gives up.
- *No menus on Windows,* as today: View's items would be reachable only through unlabeled toggles.

Guidance: [Menus and context menus](https://learn.microsoft.com/en-us/windows/apps/design/controls/menus-and-context-menus),
[Access keys](https://learn.microsoft.com/en-us/windows/apps/design/input/access-keys).
Implements: #2018.

## 6. Controls

**Decision.**

- **Corner radii:** 4 px on controls (buttons, fields, list rows, toggles); 8 px on flyouts,
  tooltips, dialogs, the content layer's corner and the window (which Windows rounds itself). These
  replace Rune's `radius::SM` 6 and `radius::LG` 12 (`rune-core/src/tok.rs:18-22`) in the Windows
  look; `radius::MD` is already 8.
- **Buttons:** standard buttons on the control fill with a 1-px stroke; the primary button in a
  dialog or form uses the accent fill with text on accent. Toolbar icon buttons are subtle:
  transparent at rest, the subtle hover and pressed fills, 4-px radius, 32 by 32 pt hit area.
- **Lists and trees:** the selected row gets the subtle hover fill plus a 3-by-16-pt accent pill at
  its left edge; rows are inset 4 pt with a 4-px radius; hover uses the same fill without the pill.
  This is how WinUI's list and navigation views mark selection.
- **Focus visuals:** Windows' two-stroke rectangle, 2 px outer in the primary text color and 1 px
  inner in the base color, offset outside the control and following its radius, shown only after
  keyboard use. Rune's `Cx::focus_ring(width, offset, color)` (`rune/src/runtime/cx.rs:556-560`)
  draws one stroke and only for keyboard focus; the Windows look sets the 2-px outer stroke with a
  1-pt offset, and the gap shows the surface under it, which is the base color on every Windows-look
  surface except the accent button. #2021 draws the inner stroke itself on accent buttons. This is a
  small gap, not filed upstream unless #2021 finds the approximation visible elsewhere.
- **Scroll bars:** the thin WinUI bar: a 2-pt thumb at rest that widens to 6 pt over the pointer,
  built from rune-kit's builders at the pin (`ScrollBarStyle::width`, `hover_width`,
  `always_visible`, `rune-kit/src/scroll_bar/style.rs:382-413`). It hides while idle and shows on
  scroll, and stays visible when the user's "Always show scrollbars" is on, read through
  `system_scroll_bars()` (`rune/src/platform/scroll_bars.rs:110-115`).
- **Dialogs:** confirmation sheets become Fluent content dialogs: centered, 320 to 548 pt wide,
  title in Subtitle, a smoke layer over the window below the title band, buttons right-aligned in
  a footer on the base color in Windows order (primary, secondary, Cancel). Enter is the default
  button, Esc is Cancel. A destructive confirmation (Delete device, the Tooling cleanup) uses a
  standard button for the destructive action and makes Cancel the default, as Microsoft's dialog
  guidance asks.
- **Context menus:** Rune's native pop-up menus (`rune/src/popup_menu/win32.rs:1-13`), which
  Windows 11 draws with its own rounded style, light or dark as the window
  (`rune/src/platform/win32/dark_mode.rs:1-5`), with the system's keyboard handling. They open on a
  right click, Shift+F10 and the Menu key, on device rows, tabs, Logs and Network rows, recordings
  and the stage. Each item can show its shortcut (`PopupItem::key_equivalent`,
  `rune/src/popup_menu/mod.rs:91`).
- **Tooltips:** after a 400-ms hover (Windows' default hover time), below the pointer, 8-px radius,
  Caption type, saying what the press does and then its shortcut in Windows spelling.
- **Keyboard navigation:** Tab and Shift+Tab through every control in reading order
  (`App::tab_visits_controls`, `rune/src/app/options.rs:249`); arrows within lists, trees, toolbars
  and tab strips; Enter and Space activate; Home, End, Page Up and Page Down in lists; Esc closes a
  flyout or cancels a dialog.

**Rune gap #2006** (anomalyco/rune#3876). `system_scroll_bars()` reads the preference on macOS
only and answers `WhenScrolling` elsewhere (`rune/src/platform/scroll_bars.rs:110-115`, `:132-137`).
simee asks Rune and never hard-codes it, so the fix arrives with a bump.

**Rejected.**

- *rune-kit's Windows scroll bar preset* (`ScrollBarStyle::windows`, Rune `dev`
  `crates/rune-kit/src/scroll_bar/style.rs:40-47`, `:273`): it is the common-controls bar, an
  always-shown 17-pt strip with arrows. Win32 dialogs use it; Windows 11 apps (Settings, File
  Explorer, WinUI) use the thin bar, and 17 pt per pane is room the panes need.
- *rune-kit overlay menus for context menus:* not the system's look or keyboard model.
- *AppKit's focus ring* (accent at 50%, `rune/src/platform/accent.rs:24-28`): Windows users read
  the two-stroke rectangle as focus.
- *macOS button order* (Cancel before the primary): Windows order is primary first.

Guidance: [Geometry](https://learn.microsoft.com/en-us/windows/apps/design/signature-experiences/geometry),
[Focus visuals](https://learn.microsoft.com/en-us/windows/apps/design/input/guidelines-for-visualfeedback),
[Dialogs](https://learn.microsoft.com/en-us/windows/apps/design/controls/dialogs-and-flyouts/dialogs),
[Scroll bars](https://learn.microsoft.com/en-us/windows/apps/design/controls/scroll-controls).
Implements: #2021.

## 7. Keyboard

**Decision.** Every shortcut uses Ctrl where macOS uses ⌘; Rune already reports ⌘ as Ctrl off
macOS (`desktop/src/split_view.rs:2368-2372`). No shortcut on Windows uses Ctrl+Alt with a letter,
a digit or an arrow. Labels spell chords in words: `Ctrl+Shift+P`, never ⌘⇧P.

**Why no Ctrl+Alt.** On Windows, AltGr arrives as Ctrl+Alt: Rune's key events carry Ctrl with Alt
as the modifiers AltGr spent (`rune/src/input/physical_input.rs:20-24`), and Windows clears both
flags while it is down (`rune/src/runtime/input/modifier_keys.rs:88-90`). A Ctrl+Alt+L binding
competes with typing ł on a Polish layout; Ctrl+Alt+S with ś; Ctrl+Alt+N with ń; Ctrl+Alt+2, 3, 7,
8, 9 and 0 with `²`, `³`, `{`, `[`, `]`, `}` on German, `~`, `#`, `` ` ``, `\`, `^`, `@` on French and
`@`, `£`, `{`, `[`, `]`, `}` on Nordic layouts; Ctrl+Alt+E with € on most of them. Microsoft's
keyboard guidance says not to use Ctrl+Alt combinations for this reason.

**The chords that change** (macOS keeps all of its own):

| Action | macOS | Windows |
|---|---|---|
| Sidebar, Inspector, Logs, Network, Frame rate, Tabs layout (`desktop/src/panes.rs:740-749`, `sidebar.rs:129-135`) | ⌘⌥S, ⌘⌥I, ⌘⌥L, ⌘⌥N, ⌘⌥F, ⌘⌥T | Ctrl+Shift+S, Ctrl+Shift+I, Ctrl+Shift+L, Ctrl+Shift+N, Ctrl+Shift+F, Ctrl+Shift+T |
| Resources | ⌘⌥R | Ctrl+Shift+U (Ctrl+Shift+R is Record) |
| A sidebar pane by position (`desktop/src/sidebar.rs:384`) | ⌘⌥1 to ⌘⌥9 | Alt+1 to Alt+9 |
| Close the focused split pane (`desktop/src/split_view.rs`) | ⌘⌥W | Ctrl+Shift+W, as Windows Terminal closes a pane |
| Focus the split pane in a direction | ⌘⌥ and an arrow | Alt and an arrow, as Windows Terminal moves pane focus |
| Settings | ⌘, | Ctrl+, |
| Run the query (Database) | ⌘↩ | Ctrl+Enter |
| Exit | ⌘Q | Alt+F4 (the window's own; no Ctrl+Q) |

**Default (owner to confirm):** the pane toggles keep their macOS letters under Ctrl+Shift, so a
user of both hosts learns one letter per pane; only Resources moves, to U. The alternative is
Ctrl+Shift+1 to 7 in View-menu order, which frees the letters but loses the mnemonic and gives
Ctrl+Shift+digit, which types symbols on AZERTY layouts before Ctrl applies.

Left Alt with a digit or an arrow doesn't collide: AltGr reports Ctrl as well, and menu access keys
are letters. Ctrl+Shift with a letter doesn't switch the input language (that hotkey fires on the
modifiers alone).

**Windows conventions added:** F11 full screen; F1 help; F10 and Alt for the menu bar; Shift+F10 and
the Menu key for context menus; Ctrl+W closes a pop-out; Ctrl+Tab and Ctrl+Shift+Tab between tabs
in the tabs layout; Alt+F4 and Alt+Space stay the system's and simee never swallows them.

**Labels.** One function renders a shortcut for display from its Rune spelling and the look:
`Ctrl+Shift+P` in the Windows look, `⌘⇧P` in macOS's. It replaces every hard-coded glyph string (the
issue counts 33, for example `desktop/src/palette.rs:28`, `record.rs:743-745`, `popout.rs:2285`,
`database.rs:1040`, `panes.rs:736`). A test fails on ⌘, ⌥ or ⇧ in a string rendered in the Windows
look. simee renders labels itself rather than with `Shortcut::menu_keycaps`, whose modifier words
depend on the build target (`rune/src/input/key_table.rs:221-224`), so a scene on a Mac would show
glyphs.

Guidance: [Keyboard accelerators](https://learn.microsoft.com/en-us/windows/apps/design/input/keyboard-accelerators),
[Keyboard (Windows UX guidelines)](https://learn.microsoft.com/en-us/windows/win32/uxguide/inter-keyboard).
Implements: #2015.

## 8. Terminology

**Decision.** `desktop/src/host_terms.rs` (#2029) is the one table of host words; it already
covers File Explorer, Exit, the Recycle Bin and Settings, and the reveal command. It gains:

| macOS | Windows |
|---|---|
| ⌘ Command, ⌥ Option, ↩ Return | Ctrl, Alt, Enter |
| Delete (the key) | Backspace |
| Get Info | Properties (Alt+Enter), where simee has an info view |
| Dock | taskbar |
| `.app` | `.exe` |
| System Settings > Privacy & Security > Camera | Settings > Privacy & security > Camera (`ms-settings:privacy-webcam`) |
| Enter Full Screen | Full screen (F11) |

`HOST` (`desktop/src/host_terms.rs:16`) becomes the look's host, so a Windows-look scene renders
Windows words on a Mac.

**Casing. Default (owner to confirm):** simee keeps one casing for menus and buttons on every host
(sentence case, as most of its labels already are: "Show in File Explorer", "New device"), and the
remaining title-case macOS menu labels ("Pop Back In", "Frame Rate") become sentence case on both
hosts. The alternative is a per-host casing table, title case on macOS and sentence case on Windows,
which doubles those strings for a difference most users don't notice.

Guidance: [Writing style](https://learn.microsoft.com/en-us/windows/apps/design/style/writing-style).
Implements: #2016.

## 9. Shell

**Decision.**

- **Taskbar:** the window's icon and identity come from #2011 (icon, version resources, a DPI-aware
  manifest) and its AppUserModelID; the Start menu shortcut from #2013.
- **Jump list:** one task, New device, and a Recent devices category of the last five devices
  opened, each starting `simee-desktop` with the device as its argument, which the running app
  receives through `single_instance` (`rune::set_jump_list`, `rune/src/jump_list.rs:1-15`, `:69`).
  macOS shows the same list in the Dock icon's menu, so both hosts gain it. #2016 carries it (shell
  actions).
- **No tray icon:** the desktop is a window app; quitting it leaves nothing running that a tray
  icon would control. Rune has one (`rune/src/tray/win32.rs`) if a later need appears.
- **No toast notifications:** the macOS desktop posts none, and the rule is notifications only where
  macOS has an equivalent. Rune's toasts (`rune-notify/src/windows.rs`) are there for the day both
  hosts get one.
- **No taskbar progress or badge** for the same reason (`rune/src/platform/win32/taskbar.rs`).

**Rejected.** *A tray icon for running devices:* emulators already outlive the window
(`simee shutdown` stops them), and a tray icon would be a second place to manage them.

Guidance: [Taskbar extensions](https://learn.microsoft.com/en-us/windows/win32/shell/taskbar-extensions).
Implements: #2016 (jump list), #2011 and #2013 (identity, shortcut).

## Scenes

The follow-up adds `SIMEE_LOOK=windows` and these headless scenes, committed as PNGs in
`docs/design/desktop-windows/` and rendered on macOS, Linux and (#2010) Windows CI. Every scene shows
Mica's solid fallback, because headless runs have no DWM and Rune excludes WARP from backdrops
(`rune/src/platform/win32/backdrop.rs:46-55`), so the pixels match on every host. Caption buttons
are a stand-in with Rune's metrics, since Rune draws them only in a real Windows window
(`frame` is crate-private, `rune/src/window/titlebar/caption.rs:54-67`): `window_frame::stand_in_caption`,
drawn when a scene emulates Windows' frame on another host. Off Windows the band keeps that build's
40 pt (`panes::TITLE_H` is a constant), so the 48-pt height shows only in Windows renders. Native menus are drawn
as a stand-in in Windows 11's menu style.

| Scene | Shows |
|---|---|
| `windows-main` | Dark, the rail layout, a booted Android phone selected: the 48-pt band with icon, menu bar, toggles, toolbar and caption buttons; the device list on the base color; the stage and inspector on the content layer; Fluent icons and Segoe-metric type |
| `windows-main-light` | The same in light, with the default accent on the selection pill and the active toggle |
| `windows-popout` | A pop-out of the same device: icon, View menu, device name, toolbar, caption buttons; solid background |
| `windows-settings` | The Settings window: title band with no menu bar, Title page heading, Subtitle groups, Fluent controls |
| `windows-menu-open` | View open from F10 then Alt+V: access keys underlined, checked panes, shortcuts in Windows spelling |
| `windows-context-menu` | A right click on a device row: the stand-in Windows 11 context menu with Show in File Explorer and shortcuts |
| `windows-dialog` | Delete device as a content dialog: smoke below the band, Windows button order, Cancel as the default |
| `windows-focus` | Focus rectangles on a toolbar button, a list row and a field (`Cx::force_focus_rings`, `rune/src/runtime/cx.rs:595`) |
| `windows-high-contrast` | `windows-main` under a contrast theme's eight colors, no backdrop |
| `windows-text-150` | `windows-main` at 150% text size (`RUNE_TEXT_SCALE=1.5`, `rune/src/platform/text_scale.rs:7`) |
| `windows-narrow` | A narrow main window: the menus collapsed into the menu button |

The first six are the issue's; the last five check the decisions in sections 2, 3, 5 and 6 that a
picture shows and a test alone doesn't.

## Rune gaps

| Gap | Upstream | What simee does until it lands |
|---|---|---|
| #2005: no Windows accent reader | anomalyco/rune#3875 (fixed at the pin) | `Cx::accent()`; Windows 11's default accent where Rune reports its fallback; never `Cx::focus_color()` |
| #2006: "Always show scrollbars" ignored | anomalyco/rune#3876 (fixed at the pin) | Nothing yet: the panes draw no scroll bars, so nothing reads `Cx::scroll_bars()` |
| #2007: no Alt, F10 or access keys in `Menubar` | anomalyco/rune#3877 | Binds F10 and Alt+letter in the window, draws underlines |
| Native Win32 menu bar skips custom-titlebar windows | anomalyco/rune#3168 (by design) | Draws its own bar in the title band (`desktop/src/menubar.rs`) |
| Caption buttons draw only in a Windows window | (not filed) | Scenes draw a stand-in with the same metrics |
| One-stroke focus ring | (not filed) | 2-px outer ring with a 1-pt gap; inner stroke drawn on accent buttons |

## Owner decisions

Each has a default this design takes until the owner says otherwise:

1. Title band height: 48 pt (Windows' tall title bar) rather than macOS's 40.
2. Pop-outs: no backdrop rather than Mica.
3. Scenes: Selawik in test and `tooling` builds for Segoe UI's metrics rather than Inter.
4. Pane toggles: Ctrl+Shift with the macOS letters (Resources on U) rather than Ctrl+Shift+digit.
5. Casing: sentence case for menus and buttons on every host rather than a per-host casing table.
