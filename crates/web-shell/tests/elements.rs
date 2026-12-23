//! Cards, seen marks, the frame's notices and counterpart, the key table
//! and the no-script document under every element.
use command_surface::Availability;
use web_shell::card::CardError;
use web_shell::keys::{KEYS, KeyAction, Place};
use web_shell::protocol::Action;
use web_shell::{Card, CardAction, Counterpart, Feed, Frame, Product, Seen, html};

fn action(name: &str, write: bool) -> Action {
    let route = format!("/v1/{name}");
    Action {
        operation: name.into(),
        label: format!("Do {name}"),
        cli: format!("app {name}"),
        key: None,
        href: (!write).then(|| route.clone()),
        route,
        write,
        availability: Availability::Enabled,
        request: "{}".into(),
    }
}

#[test]
fn card_keys_are_shown_and_each_action_is_a_form() {
    let card = Card::new(
        "Permission: Bash",
        html! { p { "rm -r build" } },
        vec![
            CardAction {
                key: 'a',
                action: action("approve", true),
            },
            CardAction {
                key: 'd',
                action: action("deny", true),
            },
        ],
    )
    .unwrap()
    .render()
    .into_string();
    assert!(card.starts_with("<shell-card tabindex=\"-1\""));
    assert_eq!(card.matches("<form method=\"post\"").count(), 2);
    assert!(card.contains("data-card-key=\"a\""));
    assert!(card.contains("<kbd>a</kbd> Do approve"));
    assert!(card.contains("Enter to use these keys"));
}

#[test]
fn cards_refuse_ambiguous_or_unwritable_actions() {
    let twice = Card::new(
        "x",
        html! {},
        vec![
            CardAction {
                key: 'a',
                action: action("approve", true),
            },
            CardAction {
                key: 'a',
                action: action("again", true),
            },
        ],
    );
    assert_eq!(twice.err(), Some(CardError::KeyTwice('a')));
    let read = Card::new(
        "x",
        html! {},
        vec![CardAction {
            key: 'a',
            action: action("read", false),
        }],
    );
    assert_eq!(read.err(), Some(CardError::NotACardAction("read".into())));
    let space = Card::new(
        "x",
        html! {},
        vec![CardAction {
            key: ' ',
            action: action("approve", true),
        }],
    );
    assert_eq!(space.err(), Some(CardError::Key(' ')));
}

#[test]
fn seen_mark_has_a_no_script_form_and_needs_a_write() {
    let markup = Seen::new(action("seen", true))
        .unwrap()
        .render()
        .into_string();
    assert!(markup.starts_with("<shell-seen data-action="));
    assert!(markup.contains("<form method=\"post\" action=\"/v1/seen\">"));
    assert!(Seen::new(action("read", false)).is_err());
}

/// The frame's fixed parts, in reading order: the header's sections, query
/// field and buttons; the view; the footer's two reproducing lines; the
/// status strip with the product's status and the key hints.
#[test]
fn frame_draws_the_header_the_footer_lines_and_the_status_strip() {
    let navigation = [
        web_shell::Navigation {
            label: "Home",
            href: "/",
            key: 'h',
            current: false,
        },
        web_shell::Navigation {
            label: "Cost",
            href: "/cost",
            key: 'c',
            current: true,
        },
    ];
    let mut frame = Frame::new(Product::Polylogue, "Cost", "/search", "polylogue cost");
    frame.query = "repo:morrow";
    frame.navigation = &navigation;
    frame.tool_call = Some("polylogue_read {\"arguments\":{}}".into());
    frame.status = html! { a href="/status" { "up to date" } };
    let page = frame
        .render(&(), &|_: &()| html! { p { "the view" } })
        .into_string();
    let order = [
        "<a class=\"wordmark\" href=\"/\">Polylogue</a>",
        "<a href=\"/\" data-go=\"h\">Home</a>",
        "<a href=\"/cost\" data-go=\"c\" aria-current=\"page\">Cost</a>",
        "<form role=\"search\" method=\"get\" action=\"/search\">",
        "name=\"q\" type=\"search\" value=\"repo:morrow\"",
        "<button class=\"primary\" type=\"submit\">Find</button>",
        "<button type=\"button\" data-open-palette=\"\">Actions<kbd>:</kbd></button>",
        "<main id=\"main\" tabindex=\"-1\"><p>the view</p></main>",
        "<code id=\"page-command\">polylogue cost</code>",
        "<code id=\"page-tool-call\">polylogue_read {&quot;arguments&quot;:{}}</code>",
        "<details id=\"key-help\">",
        "<div class=\"status-strip\" role=\"status\"><a href=\"/status\">up to date</a>",
        "<button type=\"button\" data-open-help=\"\"><kbd>?</kbd> keys</button>",
    ];
    let mut from = 0;
    for part in order {
        let at = page[from..]
            .find(part)
            .unwrap_or_else(|| panic!("{part} is missing or out of order in {page}"));
        from += at + part.len();
    }
    // Each reproducing line is its own copy target.
    assert_eq!(page.matches("<shell-copy data-copy=").count(), 2);
    // A page whose operation has no MCP surface shows the command alone.
    frame.tool_call = None;
    let page = frame.render(&(), &|_: &()| html! {}).into_string();
    assert!(!page.contains("page-tool-call"));
    assert_eq!(page.matches("<shell-copy data-copy=").count(), 1);
}

#[test]
fn frame_renders_notices_counterpart_and_feeds() {
    let feeds = [Feed {
        route: "/events",
        reference: "waiting",
        since: "p1",
        refresh: None,
    }];
    let mut frame = Frame::new(Product::Polylogue, "Timeline", "/q", "polylogue timeline");
    frame.feeds = &feeds;
    frame.notices = Some("/notices");
    frame.counterpart = Some(Counterpart::View {
        product: Product::Sinex,
        href: "https://sinex.test/day/2026-10-07",
        label: "Day 2026-10-07",
    });
    let page = frame
        .render(&(), &|_: &()| html! { p { "rows" } })
        .into_string();
    assert!(page.contains("<a href=\"/notices\" data-notices=\"\">Notices</a>"));
    assert!(page.contains("data-counterpart=\"\" href=\"https://sinex.test/day/2026-10-07\""));
    assert!(page.contains("<shell-feed data-route=\"/events\" data-reference=\"waiting\""));
    assert!(!page.contains("data-feed="));
    frame.counterpart = Some(Counterpart::Absent {
        product: Product::Sinex,
        reason: "no counterpart for a library item",
    });
    let page = frame.render(&(), &|_: &()| html! {}).into_string();
    assert!(page.contains("data-reason=\"no counterpart for a library item\""));
    // A product running alone renders nothing of the other.
    frame.counterpart = None;
    let page = frame.render(&(), &|_: &()| html! {}).into_string();
    assert!(!page.contains("data-counterpart"));
    assert!(!page.contains("Sinex"));
}

#[test]
fn same_key_same_act() {
    // A picker offers the act on its web key, with Ctrl for a letter.
    let pickers: Vec<_> = KEYS
        .iter()
        .filter_map(|binding| Some((binding.key, binding.picker?)))
        .collect();
    assert_eq!(
        pickers,
        [
            ("j", "Ctrl-j"),
            ("ArrowDown", "ArrowDown"),
            ("k", "Ctrl-k"),
            ("ArrowUp", "ArrowUp"),
            ("G", "Ctrl-Shift-g"),
            ("Enter", "Enter"),
            ("x", "Ctrl-x"),
            ("y", "Ctrl-y"),
            ("Y", "Ctrl-Shift-y"),
            ("n", "Ctrl-n"),
            ("N", "Ctrl-Shift-n"),
            ("Escape", "Escape"),
        ]
    );
    for (letter, terminal, expected) in [
        ("j", "Ctrl-j", KeyAction::Next),
        ("k", "Ctrl-k", KeyAction::Previous),
        ("y", "Ctrl-y", KeyAction::CopyMenu),
        ("x", "Ctrl-x", KeyAction::ToggleSelection),
        ("n", "Ctrl-n", KeyAction::NextMatch),
    ] {
        let binding = KEYS
            .iter()
            .find(|binding| binding.key == letter && !binding.ctrl && binding.prefix.is_none())
            .unwrap();
        assert_eq!(binding.action, expected);
        assert_eq!(binding.picker, Some(terminal));
    }
    // The shared table itself binds each key sequence once.
    for (index, binding) in KEYS.iter().enumerate() {
        assert!(
            !KEYS[index + 1..]
                .iter()
                .any(|other| other.web_key() == binding.web_key()),
            "{} is bound twice",
            binding.web_key()
        );
    }
    let go = |key| {
        KEYS.iter()
            .find(|binding| binding.prefix == Some("g") && binding.key == key)
            .map(|binding| binding.action)
    };
    assert_eq!(go("n"), Some(KeyAction::GoNotices));
    assert_eq!(go("o"), Some(KeyAction::GoCounterpart));
    assert!(
        KEYS.iter()
            .filter(|binding| binding.place == Place::Timeline)
            .all(|binding| binding.picker.is_none())
    );
}

#[test]
fn works_without_script() {
    // Every element wraps markup that works on its own: links, forms and tables.
    let card = Card::new(
        "Approve",
        html! { p { "body" } },
        vec![CardAction {
            key: 'a',
            action: action("approve", true),
        }],
    )
    .unwrap()
    .render()
    .into_string();
    let seen = Seen::new(action("seen", true))
        .unwrap()
        .render()
        .into_string();
    let copy = web_shell::CopyTarget {
        label: "reference".into(),
        forms: vec![web_shell::CopyForm {
            label: "Reference".into(),
            text: "session:a".into(),
        }],
    }
    .render(html! { code { "session:a" } })
    .into_string();
    for markup in [&card, &seen] {
        assert!(markup.contains("<form method=\"post\""), "{markup}");
    }
    assert!(copy.starts_with("<shell-copy data-copy="));
    assert!(copy.contains("<code>session:a</code>"));
    for markup in [&card, &seen, &copy] {
        assert!(!markup.contains("<script"));
        assert!(!markup.contains(" style="));
    }
}
