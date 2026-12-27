//! How the two large unions, `action` and `node`, are emitted. Kotlin only: Swift's `Action` is a
//! flat struct and its `Node` a final class, so both stay hand-written there.

use super::selection::{DEFAULT, KOTLIN, Language::Kotlin, Options};

pub const ACTION: Options = Options {
    languages: KOTLIN,
    field_types: &[
        ("platform.args", Kotlin, "Map<String, JsonElement>"),
        ("emit.context", Kotlin, "Map<String, EmitContextBinding>"),
        ("setPage.page", Kotlin, "PrototypePageTarget"),
        ("setState.value", Kotlin, "PrototypeScalar"),
        ("setData.value", Kotlin, "EmitContextBinding"),
        ("upsertData.value", Kotlin, "EmitContextBinding"),
        ("appendData.value", Kotlin, "EmitContextBinding"),
        ("prependData.value", Kotlin, "EmitContextBinding"),
        ("request.headers", Kotlin, "Map<String, JsonElement>"),
        ("request.query", Kotlin, "Map<String, JsonElement>"),
        ("request.body", Kotlin, "EmitContextBinding"),
        ("request.append", Kotlin, "PrototypeRequestAppend"),
        ("scrollTo.to", Kotlin, "JsonElement"),
    ],
    variant_docs: &[
        (
            "setData",
            "`setData`, `appendData` and `removeData` change the prototype's own `/data` on the device\n\
            (`prototype_data_actions_v1`, #12519). [path] is `/data/<RFC 6901 pointer>`; inside a `repeat`, a\n\
            whole `{index}` segment binds to the current row. [value] is an emit-context binding without\n\
            `page`: `{value}`, `{state}`, `{data}` and, in a repeat, `{item}` or `{index}`; or (with\n\
            `prototype_data_actions_v3`, #18826) `{object}` whose members are each one of those forms.",
        ),
        (
            "request",
            "An HTTP call from a tap (`prototype_network_v1`, #12523): the response goes to [into] (and its\n\
            `<into>__meta` sibling), [statusKey] follows `loading`, `success` and `error`, and [onSuccess] or\n\
            [onError] runs afterwards. [headers] and [query] entries are a literal string or a value binding\n\
            (`{state}`, `{data}`, `{value}`, and `{item}` / `{index}` in a repeat), kept as JSON because both\n\
            forms share a slot; [body] is a binding. [method] defaults to GET and [via] to `host`.",
        ),
        (
            "platform",
            "A platform call (`prototype_platform_v1`, #14294): [call] is `<module>.<op>` from the contract's\n\
            `platformModules` table, each [args] entry a value binding (`{value}`, `{state}`, `{data}`,\n\
            `{platform}`, `{item}` / `{index}` in a repeat and `{event}` inside a handler) kept as JSON. The\n\
            result goes to [into] (and `<into>__meta`), [statusKey] follows `loading`, `success` and `error`,\n\
            and [onSuccess] or [onError] runs afterwards. Dispatch is the module registry's (#14295).",
        ),
        (
            "scrollTo",
            "Moves the scroll whose id is [scroll] (`prototype_chat_scroll_v1`, #14232): [to] is `\"start\"`,\n\
            `\"end\"` or `{key: value}`, a `repeat.key` value of a row inside it, kept as JSON.",
        ),
    ],
    ..DEFAULT
};

pub const NODE: Options = Options {
    languages: KOTLIN,
    // The paste button computes its clipboard tap; it takes no authored actions.
    kotlin_hand_written_variants: &["pasteButton"],
    field_types: &[
        ("validateOn", Kotlin, "PrototypeValidateOn"),
        ("transition", Kotlin, "PrototypeTransition"),
        ("pager.peek", Kotlin, "PrototypePagerPeek"),
        ("grid.columns", Kotlin, "PrototypeGridColumns"),
        ("stack.screens", Kotlin, "Map<String, PrototypeNode>"),
        // The contract walk validates the ones kept as JSON: a one-key media source union (#14253), a
        // literal camera or a `{data}` pointer to one (#14309), and caption tracks (#14259).
        ("videoPlayer.source", Kotlin, "JsonObject"),
        ("image.placeholder", Kotlin, "JsonObject"),
        ("image.error", Kotlin, "JsonObject"),
        // `true`, `false` or `"whenVisible"` (#14253).
        ("videoPlayer.autoplay", Kotlin, "JsonElement"),
        ("map.camera", Kotlin, "JsonObject"),
        ("videoPlayer.captions", Kotlin, "List<JsonObject>"),
    ],
    field_defaults: &[
        ("image.contentScale", Kotlin, "\"fit\""),
        ("button.variant", Kotlin, "\"filled\""),
        ("card.variant", Kotlin, "\"filled\""),
        ("iconButton.variant", Kotlin, "\"standard\""),
        ("fab.size", Kotlin, "\"regular\""),
        ("topAppBar.variant", Kotlin, "\"small\""),
        ("divider.orientation", Kotlin, "\"horizontal\""),
        ("progress.variant", Kotlin, "\"linear\""),
        ("list.axis", Kotlin, "\"vertical\""),
        ("list.endThreshold", Kotlin, "3"),
        ("drawer.dismissOnSwipe", Kotlin, "true"),
        ("tooltip.caret", Kotlin, "\"auto\""),
        ("scroll.axis", Kotlin, "\"vertical\""),
        ("tabBar.scrollable", Kotlin, "false"),
        ("bottomSheet.dragHandle", Kotlin, "true"),
        ("bottomSheet.dismissOnSwipe", Kotlin, "true"),
        ("chart.xLabels", Kotlin, "\"none\""),
    ],
    field_docs: &[
        ("box.stagger", "Spaces the enters of `visibleWhen` children apart (#15247)."),
        ("row.stagger", "Spaces the enters of `visibleWhen` children apart (#15247)."),
        ("column.stagger", "Spaces the enters of `visibleWhen` children apart (#15247)."),
        ("text.linkify", "Mentions, hashtags and URLs in [text] as links (`prototype_linkify_v1`, #14233)."),
        ("image.asset", "An uploaded image asset id, or a `{light, dark}` pair of ids (#11218)."),
        ("image.zoomable", "Pinch, double-tap and pan zoom up to `maxScale` (#14208)."),
        ("icon.variant", "One of filled (default), outlined, rounded, sharp, twoTone; closed by the contract."),
        ("scroll.reverse", "Chat lists (`prototype_chat_scroll_v1`, #14232): anchored at the end of its content."),
        ("scroll.stickToEnd", "Follows rows appended while the scroll is at its end."),
        ("scroll.atEndKey", "A boolean state key the runtime keeps true while the scroll is at its end."),
        ("scroll.onStartReached", "Run once each time the scroll reaches its start, to load older history."),
    ],
    variant_docs: &[
        (
            "carousel",
            "A horizontally scrolling, snapping row of [children] (one item each, expanded from [repeat]).\n\
            [variant] is `multiBrowse` (default), `hero` or `uncontained`; [itemWidth] is the preferred or\n\
            fixed item width in dp.",
        ),
        ("iconButton", "An icon-only Material button; `variant` is standard (default), filled, tonal or outlined."),
        ("fab", "A floating action button; a `label` makes it an extended FAB, which has no `size`."),
        ("segmentedButton", "A single-select Material segmented button bound to a string state key, like a `radioGroup`."),
        ("topAppBar", "A Material top app bar with a title, an optional navigation icon and up to three actions."),
        ("divider", "A Material divider line, horizontal (default) or vertical."),
        ("badge", "A Material badge: a small dot, or a short `text` such as a count."),
        (
            "progress",
            "A Material progress indicator, linear (default) or circular: determinate over 0..[max] when bound\n\
            to a number, indeterminate otherwise.",
        ),
        (
            "dialog",
            "A Material alert dialog, open while [openWhen] holds. Its buttons and scrim close it by writing\n\
            the opposite boolean; [child] is optional custom content between the text and the buttons.",
        ),
        (
            "snackbar",
            "A Material snackbar at the bottom of the window, shown while [openWhen] holds. Without\n\
            [durationMs] it stays until its action closes it or the state changes; with it, it closes itself\n\
            by writing the opposite boolean once it has been open that long (a wall-clock timer).",
        ),
        ("timePicker", "A Material time picker bound to integer hour (0..23) and minute (0..59) state keys."),
        ("datePicker", "A Material date picker bound to a `YYYY-MM-DD` string state key."),
        (
            "chart",
            "A `chart` (#14209): a [variant] line, area, bar or ring over 1–4 [series], each the objects of a\n\
            `/data` array read through its `y` (and optional `x`) member. A ring draws its one series' latest\n\
            value against [goal]; other variants draw [goal] as a reference line.",
        ),
        ("contextMenu", "[child] with a menu of 1 to 12 [items] that a long press opens (`prototype_context_menu_v1`)."),
        (
            "popover",
            "A surface shown while [openWhen] holds: beside its parent in a window 600 dp or wider, a sheet in\n\
            a narrower one (`prototype_context_menu_v1`).",
        ),
    ],
    kotlin_base_fields: &[
        "id",
        "testTag",
        "contentDescription",
        "onTap",
        "onLongPress",
        "onDoubleTap",
        "style",
        "styleWhen",
        "visibleWhen",
        "shared",
        "sharedKey",
        "transition",
        "press",
        "animate",
        "anchor",
        "span",
        "safeAreaPadding",
        "scrollTransition",
        "scrollLinked",
        "onAppear",
        "semantics",
        "ios",
        "android",
        "keyframes",
        "attentionLoop",
    ],
    kotlin_base_docs: &[
        ("contentDescription", "The node's accessible label; replaces the label derived from its text, icon or kind."),
        (
            "transition",
            "`none`, `fade`, `expand`, `slide`, or (#14208) `slideStart`, `slideEnd` or `scale`, or (#15247)\n\
            `blurReplace`: the `visibleWhen` enter/exit; absent is fade + expand. Start and end follow the\n\
            layout direction. Written as the type alone or `{type, delayMs?}`.",
        ),
        ("press", "Draw-only press feedback, independent of the minimum touch target."),
        ("animate", "Animates styleWhen-driven draw and layout styles."),
    ],
    ..DEFAULT
};
