#!/usr/bin/env python3
"""The prototype specs `prototype-frame.py` measures, and their images.

    python3 -I scripts/bench/prototype_specs.py --write     # rewrites crates/sim-prototype/testdata/bench/*.json
    python3 -I scripts/bench/prototype_specs.py --check     # fails when one is stale
    python3 -I scripts/bench/prototype_specs.py --images DIR

Three apps an agent might write: `small` (a counter with a few buttons and a bottom sheet), `chat` (a team chat app) and
`network` (a professional network). The two large ones are product sized: several screens, tabs, long lists, images, forms,
sheets and dialogs. Every name, text and picture is made up here. The specs are checked in, so what is measured doesn't
move with this file; simee-prototype's tests check them against the contract.
"""

import json
import struct
import sys
import zlib
from pathlib import Path

OUT = Path(__file__).resolve().parents[2] / "crates/sim-prototype/testdata/bench"

# What a case's first screen says once it shows the spec, and nothing before it does.
MARKERS = {"small": "Tea timer", "chat": "Harbor Crew", "network": "Lattice"}

PEOPLE = [
    ("ada", "Ada Quill", "Design lead"),
    ("bo", "Bo Marlow", "Platform engineer"),
    ("cleo", "Cleo Varga", "Product manager"),
    ("dev", "Dev Ansari", "Data scientist"),
    ("edie", "Edie Lund", "Support lead"),
    ("finn", "Finn Okoro", "Mobile engineer"),
    ("gia", "Gia Romano", "Researcher"),
    ("hal", "Hal Winter", "Operations"),
    ("iris", "Iris Falk", "Marketing"),
    ("jun", "Jun Tanaka", "Site reliability"),
    ("kit", "Kit Barrow", "Quality engineer"),
    ("lena", "Lena Moss", "Founder"),
]
LINES = [
    "The new build is on the test track. Two people have it already.",
    "Can someone look at the sign-in screen on a small phone? The button is cut off.",
    "Notes from the call are in the folder. The short version: we ship on Thursday.",
    "I moved the review to 3 pm so the other team can join.",
    "That fixed it, thank you!",
    "The numbers for last week are up 4 percent, mostly from the new onboarding.",
    "Who has the keys to the demo room?",
    "I wrote down what we decided and what is still open. Please add what I missed before lunch.",
    "Good catch. I'll add a test for it.",
    "Lunch in ten minutes, the usual place.",
]
PHOTOS = 6


def push(screen):
    return [{"type": "push", "stack": "nav", "screen": screen}]


POP = [{"type": "pop", "stack": "nav"}]


def put(key, value):
    return {"type": "setState", "key": key, "value": value}


def text(value, kind="bodyMedium", style=None, **more):
    return {"type": "text", "text": value, "style": {"textStyle": kind, **(style or {})}, **more}


def column(*children, spacing=0, pad=None, **more):
    style = {"width": "fill", "spacing": spacing, **more.pop("style", {})}
    if pad is not None:
        style["padding"] = {"start": pad, "end": pad, "top": pad, "bottom": pad}
    return {"type": "column", "style": style, "children": list(children), **more}


def row(*children, spacing=8, **more):
    style = {"width": "fill", "spacing": spacing, "alignment": "centerStart", **more.pop("style", {})}
    return {"type": "row", "style": style, "children": list(children), **more}


def bar(title, back=True, actions=()):
    node = {"type": "topAppBar", "title": title}
    if back:
        node["navigationIcon"] = {"icon": "arrow_back", "label": "Back", "onTap": POP}
    if actions:
        node["actions"] = [{"icon": i, "label": label, "onTap": tap} for i, label, tap in actions]
    return node


def clear_of(*edges):
    return {"edges": list(edges), "types": ["systemBars"]}


def screen(*children):
    # A navigation bar keeps itself clear of the bottom, with its colour behind the system's buttons.
    edges = ["top"] if any(c["type"] == "bottomNav" for c in children) else ["top", "bottom"]
    return column(*children, style={"height": "fill"}, safeAreaPadding=clear_of(*edges))


def scrolled(*children, spacing=12, pad=16):
    return {"type": "scroll", "axis": "vertical", "style": {"weight": 1, "width": "fill"}, "child": column(*children, spacing=spacing, pad=pad)}


def rows(path, name, child, **more):
    return {
        "type": "list",
        "style": {"weight": 1, "width": "fill"},
        "repeat": {"items": {"path": path}, "as": name, "key": "id"},
        "children": [child],
        **more,
    }


def avatar(asset, size=40):
    return {"type": "image", "asset": asset, "contentScale": "crop", "contentDescription": "Picture", "style": {"width": {"dp": size}, "height": {"dp": size}, "cornerRadius": "full"}}


def section(title):
    return text(title, "titleSmall", semantics={"heading": True}, style={"padding": {"start": 16, "end": 16, "top": 16, "bottom": 4}})


def item(headline, supporting, icon, tap, **more):
    return {"type": "listItem", "headline": headline, "supporting": supporting, "leadingIcon": icon, **({"onTap": tap} if tap else {}), **more}


def sheet(key, *children):
    return {"type": "bottomSheet", "openWhen": {"key": key, "equals": True}, "detents": ["half", "full"], "dragHandle": True, "dismissOnSwipe": True, "child": column(*children, spacing=8, pad=16)}


def app(name, theme, state, root, data=None):
    spec = {"id": f"bench-{name}", "window": {"placement": {"type": "fullscreen"}}, "theme": theme, "state": state}
    if data:
        spec["data"] = data
    return {**spec, "root": root}


def theme(primary, container, background):
    colors = {"primary": primary, "onPrimary": "#FFFFFF", "primaryContainer": container, "background": background, "surface": background}
    return {"mode": "light", "colors": {"light": colors}}


def small():
    minutes = {"type": "segmentedButton", "stateKey": "kind", "options": [{"value": v, "label": v.capitalize()} for v in ("green", "black", "mint")]}
    return app(
        "small",
        theme("#2F6B4F", "#CFE9DA", "#FBFDF9"),
        {"minutes": 3, "kind": "green", "options": False, "sound": True, "started": False},
        screen(
            bar("Tea timer", back=False, actions=[("settings", "Options", [put("options", True)])]),
            scrolled(
                minutes,
                text("{minutes} min", "displayMedium", testTag="minutes"),
                text("Steep {kind} tea, then take the leaves out.", "bodyLarge"),
                row(
                    {"type": "button", "label": "Less", "variant": "outlined", "icon": "remove", "enabledWhen": {"key": "minutes", "gt": 1}, "onTap": [{"type": "decrement", "key": "minutes"}]},
                    {"type": "button", "label": "More", "variant": "tonal", "icon": "add", "onTap": [{"type": "increment", "key": "minutes"}]},
                ),
                {"type": "button", "label": "Start", "icon": "play_arrow", "visibleWhen": {"key": "started", "equals": False}, "onTap": [put("started", True)]},
                {"type": "button", "label": "Stop", "variant": "outlined", "icon": "stop", "visibleWhen": {"key": "started", "equals": True}, "onTap": [put("started", False)]},
                spacing=16,
            ),
            sheet(
                "options",
                text("Options", "titleLarge"),
                {"type": "switch", "stateKey": "sound", "label": "Play a sound"},
                {"type": "button", "label": "Done", "onTap": [put("options", False)]},
            ),
        ),
    )


def tabs(names):
    return {"type": "bottomNav", "pager": "tabs", "items": [{"label": label, "icon": icon} for label, icon in names], "safeAreaPadding": clear_of("bottom")}


def nav(screens):
    return {"type": "stack", "id": "nav", "start": "main", "style": {"width": "fill", "height": "fill"}, "screens": screens}


def pager(*pages):
    return {"type": "pager", "id": "tabs", "style": {"weight": 1, "width": "fill"}, "children": list(pages)}


def form(title, fields, submit, done):
    """A form with its fields' checks, and a button that takes only a valid one."""
    keys = [f["stateKey"] for f in fields if f.get("checks")]
    save = {"type": "button", "label": submit, "enabledWhen": {"valid": keys}, "onTap": done + POP}
    return screen(bar(title), scrolled(*fields, save))


def field(key, label, required=False, **more):
    node = {"type": "textField", "stateKey": key, "label": label, "variant": "outlined", "style": {"width": "fill"}, **more}
    if required:
        node["checks"] = [{"required": True, "message": f"{label} is needed"}]
    return node


def toggle(key, label, help_text):
    return {"type": "listItem", "headline": label, "supporting": help_text, "trailing": {"type": "switch", "stateKey": key}}


def person(i):
    return PEOPLE[i % len(PEOPLE)]


def message(i, prefix):
    who, name, _ = person(i * 5 + 1)
    return {"id": f"{prefix}{i}", "who": name, "face": f"face_{who}", "at": f"{8 + i // 8}:{(i * 7) % 60:02}", "text": LINES[(i * 3) % len(LINES)], "likes": (i * 3) % 7}


def said(tap):
    return row(
        avatar("{msg.face}"),
        column(
            row(text("{msg.who}", "labelLarge"), text("{msg.at}", "labelSmall", style={"color": "#6B6B75"})),
            text("{msg.text}"),
            row(
                {"type": "chip", "label": "Like {msg.likes}", "variant": "assist", "visibleWhen": {"key": "reactions", "equals": True}},
                {"type": "chip", "label": "Reply", "variant": "suggestion", "onTap": tap},
            ),
            spacing=4,
            style={"weight": 1},
        ),
        spacing=12,
        style={"alignment": "topStart", "padding": {"start": 16, "end": 16, "top": 8, "bottom": 8}},
    )


def talk(path, tap):
    return {"type": "scroll", "id": path.strip("/"), "reverse": True, "stickToEnd": True, "style": {"weight": 1, "width": "fill"}, "child": {**column(said(tap)), "repeat": {"items": {"path": path}, "as": "msg", "key": "id"}}}


def composer(key, path):
    send = [{"type": "appendData", "path": f"/data{path}", "value": {"object": {"id": {"generate": "id"}, "who": {"value": "You"}, "face": {"value": "face_ada"}, "at": {"value": "now"}, "text": {"state": key}, "likes": {"value": 0}}}}, put(key, "")]
    return row(
        {"type": "iconButton", "icon": "add", "contentDescription": "Attach", "onTap": [put("attach", True)]},
        {"type": "textField", "stateKey": key, "placeholder": "Message", "imeAction": "send", "onSubmit": send, "style": {"weight": 1}},
        {"type": "iconButton", "icon": "send", "variant": "filled", "contentDescription": "Send", "enabledWhen": {"key": key, "notEquals": ""}, "onTap": send},
        style={"padding": {"start": 8, "end": 8, "top": 8, "bottom": 8}},
    )


def chat():
    channels = ["general", "launch", "design-review", "mobile", "platform", "support-desk", "research-notes", "random", "hiring", "data", "travel", "coffee"]
    data = {
        "channels": [{"id": f"c{i}", "name": name, "topic": LINES[i % len(LINES)][:49], "unread": (i * 5) % 9} for i, name in enumerate(channels * 2)],
        "people": [{"id": f"p{i}", "name": name, "role": role, "face": f"face_{who}", "last": LINES[(i * 7) % len(LINES)]} for i, (who, name, role) in enumerate(PEOPLE)],
        "messages": [message(i, "m") for i in range(32)],
        "thread": [message(i + 3, "t") for i in range(12)],
        "activity": [{"id": f"a{i}", "title": f"{person(i)[1]} {verb} you in #{channels[i % 12]}", "text": LINES[(i + 4) % len(LINES)], "face": f"face_{person(i)[0]}"} for i, verb in enumerate(["mentioned", "replied to", "thanked", "invited"] * 8)],
        "files": [{"id": f"f{i}", "name": name, "size": f"{(i * 37) % 90 + 4} KB"} for i, name in enumerate(["plan.pdf", "budget.csv", "wireframes.png", "notes.txt", "survey.csv", "agenda.pdf"] * 3)],
    }
    unread = {"type": "badge", "text": "{ch.unread}", "visibleWhen": {"key": "badges", "equals": True}}
    channel = row(
        {"type": "icon", "name": "forum", "style": {"color": "#5A4B8A"}},
        column(text("{ch.name}", "titleSmall"), text("{ch.topic}", "bodySmall", style={"maxLines": 1, "overflow": "ellipsis", "color": "#6B6B75"}), style={"weight": 1}),
        unread,
        spacing=16,
        onTap=push("channel"),
        style={"padding": {"start": 16, "end": 16, "top": 10, "bottom": 10}},
    )
    face = row(
        avatar("{p.face}", 48),
        column(text("{p.name}", "titleSmall"), text("{p.last}", "bodySmall", style={"maxLines": 1, "overflow": "ellipsis"}), style={"weight": 1}),
        spacing=12,
        onTap=push("profile"),
        style={"padding": {"start": 16, "end": 16, "top": 8, "bottom": 8}},
    )
    shortcuts = {
        "type": "scroll",
        "axis": "horizontal",
        "child": row(*[{"type": "card", "variant": "filled", "onTap": push(to), "children": [column({"type": "icon", "name": icon}, text(label, "labelLarge"), text(count, "bodySmall"), spacing=4, pad=12, style={"width": {"dp": 116}})]} for icon, label, count, to in [("forum", "Threads", "3 new", "thread"), ("bookmark", "Later", "5 saved", "files"), ("description", "Files", "18 files", "files"), ("campaign", "Catch up", "12 unread", "channel")]], style={"padding": {"start": 16, "end": 16, "top": 8, "bottom": 8}, "width": "wrap"}),
    }
    home = rows("/channels", "ch", channel, header=column(shortcuts, section("Channels")), footer=item("Add a channel", "Make a place for a topic", "add", push("new_channel")))
    activity = column(
        row(*[{"type": "chip", "label": label, "variant": "filter", "stateKey": key} for label, key in [("Mentions", "f_mentions"), ("Threads", "f_threads"), ("Reactions", "f_reactions")]], style={"padding": {"start": 16, "end": 16, "top": 8, "bottom": 8}}),
        rows("/activity", "a", row(avatar("{a.face}"), column(text("{a.title}", "titleSmall"), text("{a.text}", "bodySmall"), style={"weight": 1}), spacing=12, onTap=push("thread"), style={"padding": {"start": 16, "end": 16, "top": 10, "bottom": 10}})),
        style={"height": "fill"},
    )
    you = scrolled(
        row(avatar("face_ada", 72), column(text("Ada Quill", "titleLarge"), text("Design lead, Harbor Crew"), style={"weight": 1}), spacing=16),
        {"type": "button", "label": "Set a status", "variant": "tonal", "icon": "emoji_emotions", "style": {"width": "fill"}, "onTap": [put("status_open", True)]},
        toggle("away", "Away", "Others see that you are not here"),
        toggle("quiet", "Quiet hours", "No sounds from 18:00 to 9:00"),
        {"type": "divider"},
        item("Preferences", "Theme, language, sounds", "settings", push("settings")),
        item("Files", "What you shared", "folder", push("files")),
    )
    choices = [item(label, hint, icon, [put("attach", False)]) for icon, label, hint in [("photo", "Photo", "From this device"), ("camera_alt", "Camera", "Take one now"), ("description", "Document", "PDF, text or table"), ("mic", "Voice note", "Up to one minute")]]
    screens = {
        "main": screen(
            bar("Harbor Crew", back=False, actions=[("search", "Search", push("search")), ("edit", "New message", push("new_message"))]),
            pager(home, rows("/people", "p", face), activity, you),
            tabs([("Home", "home"), ("Messages", "chat"), ("Activity", "notifications"), ("You", "person")]),
            sheet("status_open", text("Your status", "titleLarge"), {"type": "radioGroup", "stateKey": "status", "options": [{"value": v, "label": v} for v in ("In a meeting", "Commuting", "On holiday", "Focusing")]}, field("status_text", "Or your own"), {"type": "button", "label": "Save", "onTap": [put("status_open", False)]}),
        ),
        "channel": screen(bar("# launch", actions=[("group", "Members", push("members")), ("info", "Details", [put("details", True)])]), talk("/messages", push("thread")), composer("draft", "/messages"), sheet("details", text("# launch", "titleLarge"), text("Everything for the spring launch. Decisions go in the pinned notes."), toggle("mute", "Mute", "No notifications from here"), item("Files", "18 shared", "folder", push("files")), {"type": "button", "label": "Leave the channel", "variant": "outlined", "icon": "logout", "onTap": [put("leaving", True)]}), sheet("attach", text("Add to the message", "titleLarge"), *choices), {"type": "dialog", "openWhen": {"key": "leaving", "equals": True}, "title": "Leave # launch?", "text": "You can come back at any time.", "confirm": {"label": "Leave", "onTap": [put("leaving", False), {"type": "popToRoot", "stack": "nav"}]}, "dismiss": {"label": "Stay", "onTap": [put("leaving", False)]}}),
        "thread": screen(bar("Thread"), talk("/thread", [put("reactions", True)]), composer("reply", "/thread")),
        "members": screen(bar("Members", actions=[("group_add", "Invite", push("invite"))]), rows("/people", "p", face)),
        "profile": screen(bar("Profile", actions=[("more_vert", "More", [put("details", True)])]), scrolled(avatar("face_bo", 160), text("Bo Marlow", "headlineSmall"), text("Platform engineer. Keeps the lights on and the queues short."), row({"type": "button", "label": "Message", "icon": "chat", "onTap": push("channel")}, {"type": "button", "label": "Call", "icon": "call", "variant": "tonal", "onTap": [put("calling", True)]}), {"type": "divider"}, item("Local time", "14:20", "schedule", []), item("Email", "bo@harbor.example", "mail", []), item("Works with", "Ada, Jun and Kit", "groups", push("members")), {"type": "snackbar", "openWhen": {"key": "calling", "equals": True}, "text": "Calling Bo", "durationMs": 3000})),
        "search": screen(bar("Search"), {"type": "searchBar", "stateKey": "query", "placeholder": "Messages, people and files", "leadingIcon": "search", "variant": "docked"}, section("People"), rows("/people", "p", face)),
        "files": screen(bar("Files"), rows("/files", "f", item("{f.name}", "{f.size}", "description", []))),
        "new_channel": form("New channel", [field("ch_name", "Name", True), field("ch_topic", "Topic", multiline=True, minLines=3), toggle("ch_private", "Private", "Only people you invite can see it"), field("ch_people", "People to invite")], "Create", []),
        "new_message": form("New message", [field("to", "To", True), field("body", "Message", True, multiline=True, minLines=6), {"type": "checkbox", "stateKey": "urgent", "label": "Mark as urgent"}], "Send", []),
        "invite": form("Invite people", [field("invite_mail", "Email", True, keyboardType="email"), field("invite_note", "Note", multiline=True, minLines=3)], "Send the invitation", []),
        "settings": screen(bar("Preferences"), scrolled(section("Notifications"), toggle("n_all", "All messages", "Not only the ones that name you"), toggle("n_sound", "Sound", "Play a sound"), toggle("n_mail", "Email", "A summary each morning"), section("Appearance"), {"type": "segmentedButton", "stateKey": "looks", "options": [{"value": v, "label": v.capitalize()} for v in ("light", "dark", "system")]}, toggle("compact", "Compact list", "More channels on a screen"), section("Text size"), {"type": "slider", "stateKey": "size", "min": 12, "max": 24}, section("Language"), {"type": "select", "stateKey": "language", "label": "Language", "options": [{"value": v, "label": label} for v, label in (("en", "English"), ("de", "Deutsch"), ("fr", "Français"), ("ja", "日本語"))]})),
    }
    state = {"reactions": True, "badges": True, "f_mentions": True, "f_threads": False, "f_reactions": False, "away": False, "quiet": True, "status_open": False, "status": "Focusing", "status_text": "", "details": False, "attach": False, "leaving": False, "calling": False, "mute": False, "draft": "", "reply": "", "query": "", "ch_name": "", "ch_topic": "", "ch_private": False, "ch_people": "", "to": "", "body": "", "urgent": False, "invite_mail": "", "invite_note": "", "n_all": False, "n_sound": True, "n_mail": True, "looks": "system", "compact": False, "size": 16, "language": "en"}
    return app("chat", theme("#5A4B8A", "#E7DFFF", "#FDFBFF"), state, nav(screens), data)


def network():
    jobs = ["Mobile engineer", "Product designer", "Data analyst", "Support lead", "Site reliability engineer", "Technical writer", "Research assistant", "Marketing manager"]
    firms = ["Northwind Kites", "Cobalt Bakery", "Paper Lantern Labs", "Greenline Trams", "Osprey Maps", "Tidepool Health"]
    data = {
        "posts": [{"id": f"p{i}", "who": person(i)[1], "role": f"{person(i)[2]} at {firms[i % 6]}", "face": f"face_{person(i)[0]}", "photo": f"photo_{i % PHOTOS}", "ago": f"{i + 1} h", "text": f"{LINES[(i * 3) % 10]} {LINES[(i * 7 + 2) % 10]}", "likes": 12 + i * 17 % 90, "notes": i * 5 % 23} for i in range(30)],
        "invites": [{"id": f"i{i}", "name": name, "role": role, "face": f"face_{who}", "shared": 3 + i * 4} for i, (who, name, role) in enumerate(PEOPLE[4:])],
        "people": [{"id": f"s{i}", "name": name, "role": role, "face": f"face_{who}"} for i, (who, name, role) in enumerate(PEOPLE)],
        "jobs": [{"id": f"j{i}", "title": jobs[i % 8], "firm": firms[i % 6], "place": ["Lisbon", "Remote", "Oslo", "Nairobi"][i % 4], "pay": f"{48 + i * 3}k to {60 + i * 3}k", "ago": f"{i + 1} days"} for i in range(24)],
        "news": [{"id": f"n{i}", "title": f"{person(i)[1]} {what}", "text": LINES[(i * 3) % 10], "face": f"face_{person(i)[0]}"} for i, what in enumerate(["liked your post", "has a new job", "viewed your profile", "wrote about your post", "has a birthday"] * 6)],
        "chats": [{"id": f"m{i}", "name": name, "last": LINES[(i * 7) % 10], "face": f"face_{who}"} for i, (who, name, _) in enumerate(PEOPLE)],
        "messages": [message(i, "q") for i in range(24)],
    }
    act = [("thumb_up", "Like", [put("liked", True)]), ("comment", "Comment", push("post")), ("repeat", "Repost", [put("reposting", True)]), ("send", "Send", push("conversation"))]
    post = {
        "type": "card",
        "variant": "outlined",
        "style": {"width": "fill"},
        "children": [
            column(
                row(avatar("{post.face}", 48), column(text("{post.who}", "titleSmall"), text("{post.role}", "bodySmall", style={"maxLines": 1, "overflow": "ellipsis"}), text("{post.ago}", "labelSmall"), style={"weight": 1}), {"type": "iconButton", "icon": "more_horiz", "contentDescription": "More", "onTap": [put("post_menu", True)]}, spacing=12, onTap=push("profile")),
                text("{post.text}", style={"maxLines": 4, "overflow": "ellipsis"}),
                {"type": "image", "asset": "{post.photo}", "contentScale": "crop", "contentDescription": "Photo of the post", "style": {"width": "fill", "aspectRatio": 1.6, "cornerRadius": 8}, "onTap": push("post")},
                text("{post.likes} likes, {post.notes} comments", "labelMedium"),
                {"type": "divider"},
                row(*[{"type": "iconButton", "icon": icon, "contentDescription": label, "onTap": tap} for icon, label, tap in act], style={"arrangement": "spaceAround"}),
                spacing=8,
                pad=12,
            )
        ],
    }
    start = {"type": "card", "variant": "filled", "style": {"width": "fill"}, "onTap": push("write"), "children": [row(avatar("face_cleo"), text("Write a post", "bodyLarge", style={"weight": 1}), {"type": "icon", "name": "photo"}, spacing=12, style={"padding": {"start": 12, "end": 12, "top": 12, "bottom": 12}})]}
    feed = rows("/posts", "post", post, header=start, footer=text("You have seen it all"), spacing=12, contentPadding=12)
    invite = row(avatar("{inv.face}", 48), column(text("{inv.name}", "titleSmall"), text("{inv.role}", "bodySmall"), text("{inv.shared} shared contacts", "labelSmall"), style={"weight": 1}), {"type": "iconButton", "icon": "close", "contentDescription": "Ignore", "onTap": [{"type": "removeData", "path": "/data/invites", "where": {"field": "id", "equals": {"item": "id"}}}]}, {"type": "iconButton", "icon": "check", "variant": "filled", "contentDescription": "Accept", "onTap": [put("accepted", True)]}, spacing=12, style={"padding": {"start": 16, "end": 16, "top": 8, "bottom": 8}})
    contact = {"type": "card", "variant": "outlined", "onTap": push("profile"), "children": [column(avatar("{s.face}", 72), text("{s.name}", "titleSmall"), text("{s.role}", "bodySmall"), {"type": "button", "label": "Connect", "variant": "outlined", "onTap": [put("accepted", True)]}, spacing=6, pad=12, style={"alignment": "topCenter"})]}
    people = scrolled(section("Invitations"), {**column(invite), "repeat": {"items": {"path": "/invites"}, "as": "inv", "key": "id"}}, section("People you may know"), {"type": "grid", "columns": 2, "style": {"width": "fill", "spacing": 8, "runSpacing": 8}, "repeat": {"items": {"path": "/people"}, "as": "s", "key": "id"}, "children": [contact]}, pad=0)
    job = row({"type": "icon", "name": "work", "style": {"color": "#1F5F8B"}}, column(text("{j.title}", "titleSmall"), text("{j.firm}, {j.place}", "bodySmall"), text("{j.pay}", "labelMedium"), style={"weight": 1}), {"type": "iconButton", "icon": "bookmark_border", "contentDescription": "Save", "onTap": [put("saved", True)]}, spacing=16, onTap=push("job"), style={"padding": {"start": 16, "end": 16, "top": 10, "bottom": 10}})
    filters = {"type": "scroll", "axis": "horizontal", "child": row(*[{"type": "chip", "label": label, "variant": "filter", "stateKey": key} for label, key in [("Remote", "j_remote"), ("Full time", "j_full"), ("Entry level", "j_entry"), ("This week", "j_week"), ("Near me", "j_near")]], style={"padding": {"start": 16, "end": 16, "top": 8, "bottom": 8}, "width": "wrap"})}
    news = row(avatar("{n.face}"), column(text("{n.title}", "titleSmall"), text("{n.text}", "bodySmall", style={"maxLines": 2, "overflow": "ellipsis"}), style={"weight": 1}), spacing=12, onTap=push("post"), style={"padding": {"start": 16, "end": 16, "top": 10, "bottom": 10}})
    known = row(avatar("{c.face}", 48), column(text("{c.name}", "titleSmall"), text("{c.last}", "bodySmall", style={"maxLines": 1, "overflow": "ellipsis"}), style={"weight": 1}), spacing=12, onTap=push("conversation"), style={"padding": {"start": 16, "end": 16, "top": 8, "bottom": 8}})
    history = [("Paper Lantern Labs", "Product manager", "2023 to now"), ("Osprey Maps", "Product owner", "2019 to 2023"), ("Greenline Trams", "Analyst", "2016 to 2019")]
    screens = {
        "main": screen(
            bar("Lattice", back=False, actions=[("search", "Search", push("search")), ("chat", "Messages", push("chats"))]),
            pager(feed, people, rows("/news", "n", news), rows("/jobs", "j", job, header=filters)),
            tabs([("Home", "home"), ("Network", "groups"), ("Alerts", "notifications"), ("Jobs", "work")]),
            sheet("post_menu", *[item(label, hint, icon, [put("post_menu", False)]) for icon, label, hint in [("bookmark", "Save", "Find it later in your profile"), ("link", "Copy the link", "Share it anywhere"), ("visibility_off", "Hide", "See less like this"), ("flag", "Report", "Tell us what is wrong")]]),
            {"type": "dialog", "openWhen": {"key": "reposting", "equals": True}, "title": "Repost?", "text": "Your contacts will see it.", "confirm": {"label": "Repost", "onTap": [put("reposting", False)]}, "dismiss": {"label": "Cancel", "onTap": [put("reposting", False)]}},
            {"type": "snackbar", "openWhen": {"key": "accepted", "equals": True}, "text": "Added to your network", "durationMs": 3000},
        ),
        "post": screen(bar("Post"), scrolled(row(avatar("face_gia", 48), column(text("Gia Romano", "titleSmall"), text("Researcher at Osprey Maps", "bodySmall"), style={"weight": 1}), spacing=12), text(" ".join(LINES[:5])), {"type": "image", "asset": "photo_2", "contentScale": "crop", "contentDescription": "Photo of the post", "style": {"width": "fill", "aspectRatio": 1.4}}, section("Comments"), {**column(said([put("liked", True)])), "repeat": {"items": {"path": "/messages"}, "as": "msg", "key": "id"}}), composer("comment", "/messages")),
        "profile": screen(bar("Profile", actions=[("share", "Share", [put("post_menu", True)])]), scrolled({"type": "image", "asset": "photo_0", "contentScale": "crop", "contentDescription": "Cover", "style": {"width": "fill", "height": {"dp": 140}}}, avatar("face_cleo", 112), text("Cleo Varga", "headlineSmall"), text("Product manager at Paper Lantern Labs. Maps, trams and good tea."), row({"type": "button", "label": "Connect", "onTap": [put("accepted", True)]}, {"type": "button", "label": "Message", "variant": "outlined", "onTap": push("conversation")}), section("About"), text(" ".join(LINES[5:9])), section("Experience"), *[item(f"{role}, {firm}", when, "work", []) for firm, role, when in history], section("Skills"), {"type": "flow", "style": {"spacing": 8, "runSpacing": 8}, "children": [{"type": "chip", "label": skill, "variant": "suggestion"} for skill in ["Roadmaps", "Interviews", "Maps", "SQL", "Workshops", "Writing", "Accessibility", "Pricing"]]}, {"type": "button", "label": "Edit your profile", "variant": "tonal", "icon": "edit", "onTap": push("edit")})),
        "job": screen(bar("Job", actions=[("bookmark_border", "Save", [put("saved", True)])]), scrolled(text("Mobile engineer", "headlineSmall"), text("Northwind Kites, Lisbon", "titleMedium"), row({"type": "chip", "label": "Full time", "variant": "assist"}, {"type": "chip", "label": "Remote possible", "variant": "assist"}), text(" ".join(LINES)), section("What you bring"), *[item(want, "Asked for", "check_circle", []) for want in ["Three years with mobile apps", "Care for slow phones", "Clear writing", "Tests as a habit"]], {"type": "button", "label": "Apply", "style": {"width": "fill"}, "onTap": push("apply")})),
        "apply": form("Apply", [field("a_name", "Name", True), field("a_mail", "Email", True, keyboardType="email"), field("a_phone", "Phone", keyboardType="phone"), {"type": "select", "stateKey": "a_from", "label": "When can you start?", "options": [{"value": v, "label": v.capitalize()} for v in ("now", "next month", "later")]}, field("a_note", "Why this job?", True, multiline=True, minLines=5), {"type": "checkbox", "stateKey": "a_follow", "label": "Follow Northwind Kites"}], "Send the application", []),
        "edit": form("Edit your profile", [field("e_name", "Name", True), field("e_head", "Headline", True), field("e_about", "About", multiline=True, minLines=5), field("e_city", "City"), toggle("e_open", "Open to work", "Recruiters can see it"), toggle("e_public", "Public profile", "Anyone can read it")], "Save", []),
        "write": form("Write a post", [field("w_text", "What do you want to say?", True, multiline=True, minLines=8), {"type": "radioGroup", "stateKey": "w_who", "options": [{"value": "all", "label": "Everyone"}, {"value": "contacts", "label": "Your contacts"}]}], "Post", []),
        "search": screen(bar("Search"), {"type": "searchBar", "stateKey": "query", "placeholder": "People, jobs and posts", "leadingIcon": "search", "variant": "docked"}, section("Jobs"), rows("/jobs", "j", job)),
        "chats": screen(bar("Messages", actions=[("edit", "New", push("conversation"))]), rows("/chats", "c", known)),
        "conversation": screen(bar("Dev Ansari"), talk("/messages", [put("liked", True)]), composer("draft", "/messages")),
    }
    state = {"reactions": False, "liked": False, "reposting": False, "post_menu": False, "accepted": False, "saved": False, "attach": False, "j_remote": True, "j_full": False, "j_entry": False, "j_week": False, "j_near": False, "comment": "", "draft": "", "query": "", "a_name": "", "a_mail": "", "a_phone": "", "a_from": "now", "a_note": "", "a_follow": True, "e_name": "Cleo Varga", "e_head": "Product manager", "e_about": "", "e_city": "", "e_open": False, "e_public": True, "w_text": "", "w_who": "all"}
    return app("network", theme("#1F5F8B", "#CFE5F7", "#FAFCFF"), state, nav(screens), data)


SPECS = {"small": small, "chat": chat, "network": network}


def written(name):
    return json.dumps(SPECS[name](), ensure_ascii=False, indent=1) + "\n"


def png(size, height, pixel):
    """An RGB PNG whose color at a place `pixel` says."""
    lines = b"".join(b"\0" + bytes(v for x in range(size) for v in pixel(x, y)) for y in range(height))

    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, height, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(lines, 6)) + chunk(b"IEND", b"")


def images(name):
    """The assets of a spec, by id: a face for each person, and photos."""
    if name == "small":
        return {}

    def face(i):
        warm, cool = (40 + i * 17) % 200, (190 - i * 13) % 200
        return lambda x, y: (240, 215 - i * 6, 190 - i * 5) if (x - 64) ** 2 + (y - 52) ** 2 < 900 or (x - 64) ** 2 + (y - 140) ** 2 < 3000 else (warm, cool, 150)

    def photo(i):
        hill = 150 + i * 20
        return lambda x, y: (60 + i * 20, 110 + (x * 3 + y) % 40, 70) if y > hill + ((x + i * 60) % 200 - 100) ** 2 // 160 else (150 + y // 4, 190 + y // 8, 235 - i * 9)

    found = {f"face_{who}": png(128, 128, face(i)) for i, (who, _, _) in enumerate(PEOPLE)}
    if name == "network":
        found.update({f"photo_{i}": png(480, 300, photo(i)) for i in range(PHOTOS)})
    return found


def write_images(name, directory):
    """Writes a spec's images and answers `prototype_stamp`'s `assets`."""
    directory.mkdir(parents=True, exist_ok=True)
    assets = []
    for asset, body in images(name).items():
        path = directory / f"{asset}.png"
        path.write_bytes(body)
        assets.append({"id": asset, "path": str(path)})
    return assets


def main(args):
    if args[:1] == ["--images"] and len(args) == 2:
        for name in SPECS:
            write_images(name, Path(args[1]) / name)
        return 0
    if args == ["--write"]:
        OUT.mkdir(parents=True, exist_ok=True)
        for name in SPECS:
            (OUT / f"{name}.json").write_text(written(name), encoding="utf-8")
        return 0
    if args == ["--check"]:
        stale = [n for n in SPECS if not (OUT / f"{n}.json").is_file() or (OUT / f"{n}.json").read_text(encoding="utf-8") != written(n)]
        if stale:
            print(f"stale: {', '.join(stale)}: run scripts/bench/prototype_specs.py --write", file=sys.stderr)
        return 1 if stale else 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
