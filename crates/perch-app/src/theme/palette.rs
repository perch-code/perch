use floem::peniko::Color;
use perch_core::config::Theme;

#[cfg(test)]
use super::dark_check;
use super::{current_palette, rgb, Appearance};

// Keep the six versions of each role together. The same table supplies both
// the live style functions and the explicit palette used by Settings previews.
macro_rules! palettes {
    ($( $(#[$doc:meta])* $role:ident: $cl:literal, $cd:literal; $wl:literal, $wd:literal; $bl:literal, $bd:literal; )*) => {
        pub struct Palette {
            $(pub $role: Color,)*
        }

        const CLASSIC_LIGHT: Palette = Palette { $($role: rgb($cl),)* };
        const CLASSIC_DARK: Palette = Palette { $($role: rgb($cd),)* };
        const LINEN_LIGHT: Palette = Palette { $($role: rgb($wl),)* };
        const LINEN_DARK: Palette = Palette { $($role: rgb($wd),)* };
        const MIST_LIGHT: Palette = Palette { $($role: rgb($bl),)* };
        const MIST_DARK: Palette = Palette { $($role: rgb($bd),)* };

        $(
            $(#[$doc])*
            #[allow(dead_code)]
            pub fn $role() -> Color {
                let (theme, appearance) = current_palette();
                #[cfg(test)]
                dark_check::served(
                    colors(theme, Appearance::Light).$role,
                    colors(theme, Appearance::Dark).$role,
                );
                colors(theme, appearance).$role
            }
        )*
    };
}

palettes! {
    //                     Classic light/dark    Warm Linen light/dark   Blue Mist light/dark

    // Main surfaces
    canvas:                0xffffff, 0x181818;    0xfffdf7, 0x24231f;      0xfafcfc, 0x1d252c;
    canvas_subtle:         0xf7f7f5, 0x1f1f1f;    0xf8f4ea, 0x2b2923;      0xf0f5f7, 0x222e37;
    canvas_hover:          0xeeeeeb, 0x282828;    0xeeeadf, 0x353228;      0xe5eef2, 0x293a47;
    /// The surface behind Perch controls, including the foot of a local thread.
    perch_bg:              0xf4f4f2, 0x212121;    0xf6f1e2, 0x352f24;      0xecf2f4, 0x2b3943;
    /// An inline review thread on GitHub.
    review_comment_bg:     0xffffff, 0x181818;    0xfaf5e4, 0x302b22;      0xf8f4e9, 0x2c2e2b;
    border:                0xddddd9, 0x3a3a3a;    0xdfdaca, 0x494338;      0xd7e2e7, 0x354754;
    border_muted:          0xebebe8, 0x2b2b2b;    0xece6d8, 0x38342c;      0xe5edf0, 0x2a3a46;
    fg:                    0x252523, 0xdcdcd9;    0x343b3b, 0xe5e0d6;      0x2b3d48, 0xdde8ef;
    fg_muted:              0x686863, 0xa9a9a4;    0x5c6764, 0xbcb5a9;      0x506773, 0xb0c0ca;
    fg_subtle:             0x989892, 0x7c7c78;    0x717c78, 0xa8a095;      0x657c88, 0x94a8b4;
    accent:                0x32322f, 0xdcdcd9;    0x486577, 0xc2d7e3;      0x375d74, 0xbad8ea;
    accent_subtle:         0xe9e9e6, 0x2e2e2c;    0xdfebef, 0x344651;      0xdbe8ef, 0x314959;
    action_hover:          0x43433f, 0xf0f0ed;    0x345569, 0xd6e7ef;      0x274c62, 0xcfe7f5;
    badge_bg:              0xededea, 0x2e2e2c;    0xf1ebde, 0x3a352c;      0xe7eff3, 0x2b3d49;

    // Conversation and inline review threads
    /// The file around a group of threads and their code snippets.
    file_group_bg:         0xf1f4f8, 0x20252c;    0xf3efe3, 0x302d25;      0xe7eff4, 0x25333e;
    /// Private badges and questions within a shared thread.
    private_bg:            0xe1f4f0, 0x173532;    0xe5f2e9, 0x203930;      0xdcf2ef, 0x183d3d;
    private_border:        0x9dcec5, 0x37665f;    0xaacdbb, 0x456b59;      0x95c9c7, 0x366969;
    private_fg:            0x09675f, 0x8fe2d2;    0x256750, 0xa3debd;      0x096366, 0x8bdedb;
    /// The whole agent comment, including its avatar and byline.
    agent_comment_bg:      0xe9f3ff, 0x1b2c40;    0xe9f2f7, 0x263644;      0xe1f0fc, 0x213a50;
    /// The agent's avatar disc.
    activity_bg:           0xdbeaff, 0x253e59;    0xd9e9f1, 0x304553;      0xd2e7fa, 0x2b4860;
    /// Connectors, secondary text and commands in an agent's timeline.
    activity_line:         0xb6cde3, 0x415d78;    0xbacfd2, 0x516976;      0xabc7dd, 0x466681;
    activity_muted:        0x506984, 0xb0c4db;    0x536967, 0xbfcfc9;      0x446581, 0xb5d0e3;
    activity_text:         0x334b64, 0xd5e2f0;    0x3b504f, 0xe1e5df;      0x2d5069, 0xd5e8f7;
    /// Agent bylines, activity and links on the thread headings.
    review_accent:         0x255e9f, 0x94c4ff;    0x35617b, 0xa5cee5;      0x265f88, 0x9ed4f6;

    /// High severity, failed commands and line counts on the tinted surfaces.
    review_error:          0xbc2935, 0xff8080;    0xb1362e, 0xff9783;      0xb42b39, 0xff9092;
    activity_added:        0x196f3b, 0x6ed28a;    0x326b3e, 0x8ed19d;      0x156d48, 0x76d6a6;

    // Navigation
    nav_canvas:            0xffffff, 0x181818;    0xf4f0e4, 0x2b2822;      0xeaf1f5, 0x24333f;
    nav_control_border:    0xe5e4e5, 0x333333;    0xdfd9c9, 0x494337;      0xd2e0e7, 0x3b4d5a;
    nav_divider:           0xededed, 0x2b2b2b;    0xe7e1d3, 0x413a2f;      0xdde7ec, 0x314350;
    nav_hover:             0xf8f8f8, 0x1f1f1f;    0xeee9dc, 0x343026;      0xe1ebf0, 0x2b3d4a;
    nav_selected:          0xf4f4f4, 0x242424;    0xdfebef, 0x344654;      0xd5e5ee, 0x304757;
    nav_selected_pressed:  0xeeeeee, 0x2b2b2b;    0xd4e4eb, 0x384a58;      0xcbdde8, 0x344b5b;
    nav_fg:                0x191a1c, 0xdfdfdf;    0x303b3c, 0xe9e3d8;      0x283e4a, 0xe4edf3;
    /// A read notification's title is quieter than an unread notification.
    nav_read:              0x5b5b5e, 0xbababa;    0x515c5a, 0xc7c6be;      0x4a606d, 0xbeced8;
    nav_muted:             0x88888a, 0x8c8c8c;    0x59645f, 0xbebab0;      0x4c636f, 0xb7cbd7;
    nav_subtle:            0xa3a3a5, 0x747474;    0x5c655e, 0xbcb6ac;      0x4d626e, 0xb2c5d1;
    nav_added:             0x3b8f55, 0x5cb877;    0x3c6e50, 0x9acaac;      0x36684d, 0x9cceb0;
    nav_deleted:           0xc94a4f, 0xe5676c;    0x924d4d, 0xeba9a1;      0x8d484e, 0xecaaa9;

    // Menu surfaces
    menu_bg:               0xffffff, 0x212121;    0xfffdf7, 0x2b2923;      0xfafcfc, 0x283641;
    menu_pointed:          0xf7f7f7, 0x2a2a2a;    0xf4f0e6, 0x363227;      0xebf2f5, 0x304451;
    menu_hover:            0xf2f2f2, 0x2f2f2f;    0xdfebef, 0x354958;      0xdbe9f0, 0x365266;
    menu_separator:        0xededed, 0x333333;    0xeae4d5, 0x433d31;      0xe2ebef, 0x3b4d5a;

    // Code and files
    code_bg:               0xffffff, 0x181818;    0xfffdf7, 0x24231f;      0xfafcfc, 0x1d252c;
    gutter_bg:             0xfcfdfd, 0x1a1a1a;    0xfcf9f0, 0x282620;      0xf2f6f8, 0x222d36;
    gutter_fg:             0x8c959f, 0x6e7681;    0x66706b, 0xada79a;      0x58707d, 0x9eb2bf;
    rail_bg:               0xfafbfc, 0x1b1b1b;    0xf9f6ec, 0x2b2822;      0xf0f5f8, 0x24333f;
    syntax_default:        0x1f2328, 0xe6edf3;    0x333f43, 0xe9e3d8;      0x2e414d, 0xe2edf3;
    diff_added_bg:         0xe6ffec, 0x1b2c1e;    0xedf4ee, 0x26372a;      0xe9f3ed, 0x253b32;
    diff_deleted_bg:       0xffebe9, 0x3a2120;    0xfaeee8, 0x3a2927;      0xf8ece9, 0x3d2f32;
    diff_added_bar:        0x2da44e, 0x3fb950;    0x588766, 0x86b895;      0x518168, 0x86bca0;
    diff_deleted_bar:      0xcf222e, 0xf85149;    0xb06a62, 0xd29287;      0xa96060, 0xd59494;
    diff_deleted_fg:       0x825a57, 0xa8908d;    0x815853, 0xc9a59e;      0x7f5458, 0xcaa6a7;
    diff_filler_bg:        0xf1f3f5, 0x212121;    0xf4f0e5, 0x2b2923;      0xeaf0f3, 0x25323c;
    diff_divider_bg:       0xddf4ff, 0x1b2533;    0xe7eef0, 0x2b3842;      0xe3edf4, 0x2b3b48;
    diff_expander_bg:      0xb6e3ff, 0x254674;    0xd7e6ec, 0x354958;      0xd3e4ee, 0x345063;
}

/// Read a particular palette without changing the app's theme.
pub fn colors(theme: Theme, appearance: Appearance) -> &'static Palette {
    match (theme, appearance) {
        (Theme::Classic, Appearance::Light) => &CLASSIC_LIGHT,
        (Theme::Classic, Appearance::Dark) => &CLASSIC_DARK,
        (Theme::WarmLinen, Appearance::Light) => &LINEN_LIGHT,
        (Theme::WarmLinen, Appearance::Dark) => &LINEN_DARK,
        (Theme::BlueMist, Appearance::Light) => &MIST_LIGHT,
        (Theme::BlueMist, Appearance::Dark) => &MIST_DARK,
    }
}

#[test]
fn review_text_contrasts_with_its_surfaces_in_every_palette() {
    for theme in Theme::ALL {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let p = colors(theme, appearance);
            for (ink, background) in [
                (p.fg_muted, p.canvas),
                (p.fg_muted, p.file_group_bg),
                (p.fg_muted, p.perch_bg),
                (p.fg_muted, p.private_bg),
                (p.fg, p.agent_comment_bg),
                (p.fg_muted, p.agent_comment_bg),
                (p.activity_muted, p.agent_comment_bg),
                (p.activity_text, p.agent_comment_bg),
                (p.review_error, p.perch_bg),
                (p.review_error, p.agent_comment_bg),
                (p.activity_added, p.agent_comment_bg),
                (p.private_fg, p.agent_comment_bg),
                (p.fg_muted, p.activity_bg),
                (p.private_fg, p.private_bg),
                (p.private_fg, p.perch_bg),
                (p.review_accent, p.canvas),
                (p.review_accent, p.canvas_subtle),
                (p.review_accent, p.perch_bg),
                (p.review_accent, p.private_bg),
                (p.review_accent, p.agent_comment_bg),
                (p.review_accent, p.activity_bg),
            ] {
                let a = ink.discard_alpha().relative_luminance();
                let b = background.discard_alpha().relative_luminance();
                let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(
                    contrast >= 4.5,
                    "{theme:?} {appearance:?} {ink:?} on {background:?} has {contrast:.2} contrast"
                );
            }
        }
    }
}
