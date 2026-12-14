//! Typed semantic colors shared by every Explorer UI surface.

use std::sync::atomic::{AtomicBool, Ordering};

/// Platform dark-mode hint for desktops the GPUI platform cannot read directly
/// (Linux without a portal color-scheme preference). Never set on Windows.
static PLATFORM_DARK_HINT: AtomicBool = AtomicBool::new(false);

/// Records the platform's own dark-mode reading; the next frame applies it.
pub fn set_platform_dark_hint(dark: bool) {
    PLATFORM_DARK_HINT.store(dark, Ordering::Relaxed);
}

/// Last platform dark-mode hint (`false` when no platform monitor runs).
pub fn platform_dark_hint() -> bool {
    PLATFORM_DARK_HINT.load(Ordering::Relaxed)
}

/// An sRGB color with an explicit alpha channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rgba8 {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

impl Rgba8 {
    pub const fn opaque(red: u8, green: u8, blue: u8) -> Self {
        Self {
            red,
            green,
            blue,
            alpha: u8::MAX,
        }
    }

    pub fn to_gpui(self) -> gpui::Rgba {
        gpui::Rgba {
            r: f32::from(self.red) / 255.0,
            g: f32::from(self.green) / 255.0,
            b: f32::from(self.blue) / 255.0,
            a: f32::from(self.alpha) / 255.0,
        }
    }
}

/// Shared modal backdrop used by Explorer-style dialogs.
pub const MODAL_BACKDROP: Rgba8 = Rgba8 {
    red: 0,
    green: 0,
    blue: 0,
    alpha: 51,
};

/// Shell-owned colors used only by the geometry-stable navigation fallback.
/// Native Shell bitmap payloads replace this palette as they arrive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NavigationIconPalette {
    pub home: Rgba8,
    pub gallery: Rgba8,
    pub gallery_border: Rgba8,
    pub one_drive: Rgba8,
    pub computer: Rgba8,
    pub computer_border: Rgba8,
    pub downloads: Rgba8,
    pub documents: Rgba8,
    pub music: Rgba8,
    pub videos: Rgba8,
    pub folder: Rgba8,
    pub drive: Rgba8,
    pub drive_border: Rgba8,
}

impl NavigationIconPalette {
    pub const WINDOWS_11: Self = Self {
        home: Rgba8::opaque(242, 140, 40),
        gallery: Rgba8::opaque(26, 163, 232),
        gallery_border: Rgba8::opaque(8, 124, 193),
        one_drive: Rgba8::opaque(21, 155, 228),
        computer: Rgba8::opaque(55, 185, 212),
        computer_border: Rgba8::opaque(36, 103, 124),
        downloads: Rgba8::opaque(0, 183, 160),
        documents: Rgba8::opaque(142, 175, 208),
        music: Rgba8::opaque(231, 121, 114),
        videos: Rgba8::opaque(138, 43, 226),
        folder: Rgba8::opaque(255, 200, 61),
        drive: Rgba8::opaque(216, 216, 216),
        drive_border: Rgba8::opaque(122, 122, 122),
    };
}

/// Stable identifiers used by diagnostics and contract tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SemanticColorSlot {
    Surface,
    SubtleSurface,
    ControlFill,
    ControlHover,
    ControlPressed,
    SelectedActive,
    SelectedText,
    SelectedInactive,
    Divider,
    TextPrimary,
    TextSecondary,
    TextDisabled,
    Focus,
    Danger,
    Accent,
    ToolbarFill,
    AddressFill,
    SearchFill,
    RowHover,
    FileRowHover,
    FileRowSelectedActive,
    FileRowSelectedInactive,
    FileRowFocusOutline,
    FileRowSelectedText,
    MenuFill,
    CaptionHover,
}

impl SemanticColorSlot {
    pub const ALL: [Self; 26] = [
        Self::Surface,
        Self::SubtleSurface,
        Self::ControlFill,
        Self::ControlHover,
        Self::ControlPressed,
        Self::SelectedActive,
        Self::SelectedText,
        Self::SelectedInactive,
        Self::Divider,
        Self::TextPrimary,
        Self::TextSecondary,
        Self::TextDisabled,
        Self::Focus,
        Self::Danger,
        Self::Accent,
        Self::ToolbarFill,
        Self::AddressFill,
        Self::SearchFill,
        Self::RowHover,
        Self::FileRowHover,
        Self::FileRowSelectedActive,
        Self::FileRowSelectedInactive,
        Self::FileRowFocusOutline,
        Self::FileRowSelectedText,
        Self::MenuFill,
        Self::CaptionHover,
    ];
}

/// Complete semantic palette. Adding a slot requires updating every constructor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SemanticColors {
    pub surface: Rgba8,
    pub subtle_surface: Rgba8,
    pub control_fill: Rgba8,
    pub control_hover: Rgba8,
    pub control_pressed: Rgba8,
    pub selected_active: Rgba8,
    pub selected_text: Rgba8,
    pub selected_inactive: Rgba8,
    pub divider: Rgba8,
    pub text_primary: Rgba8,
    pub text_secondary: Rgba8,
    pub text_disabled: Rgba8,
    pub focus: Rgba8,
    pub danger: Rgba8,
    pub accent: Rgba8,
    pub toolbar_fill: Rgba8,
    pub address_fill: Rgba8,
    pub search_fill: Rgba8,
    pub row_hover: Rgba8,
    pub file_row_hover: Rgba8,
    pub file_row_selected_active: Rgba8,
    pub file_row_selected_inactive: Rgba8,
    pub file_row_focus_outline: Rgba8,
    pub file_row_selected_text: Rgba8,
    pub menu_fill: Rgba8,
    pub caption_hover: Rgba8,
}

impl SemanticColors {
    pub const fn get(self, slot: SemanticColorSlot) -> Rgba8 {
        match slot {
            SemanticColorSlot::Surface => self.surface,
            SemanticColorSlot::SubtleSurface => self.subtle_surface,
            SemanticColorSlot::ControlFill => self.control_fill,
            SemanticColorSlot::ControlHover => self.control_hover,
            SemanticColorSlot::ControlPressed => self.control_pressed,
            SemanticColorSlot::SelectedActive => self.selected_active,
            SemanticColorSlot::SelectedText => self.selected_text,
            SemanticColorSlot::SelectedInactive => self.selected_inactive,
            SemanticColorSlot::Divider => self.divider,
            SemanticColorSlot::TextPrimary => self.text_primary,
            SemanticColorSlot::TextSecondary => self.text_secondary,
            SemanticColorSlot::TextDisabled => self.text_disabled,
            SemanticColorSlot::Focus => self.focus,
            SemanticColorSlot::Danger => self.danger,
            SemanticColorSlot::Accent => self.accent,
            SemanticColorSlot::ToolbarFill => self.toolbar_fill,
            SemanticColorSlot::AddressFill => self.address_fill,
            SemanticColorSlot::SearchFill => self.search_fill,
            SemanticColorSlot::RowHover => self.row_hover,
            SemanticColorSlot::FileRowHover => self.file_row_hover,
            SemanticColorSlot::FileRowSelectedActive => self.file_row_selected_active,
            SemanticColorSlot::FileRowSelectedInactive => self.file_row_selected_inactive,
            SemanticColorSlot::FileRowFocusOutline => self.file_row_focus_outline,
            SemanticColorSlot::FileRowSelectedText => self.file_row_selected_text,
            SemanticColorSlot::MenuFill => self.menu_fill,
            SemanticColorSlot::CaptionHover => self.caption_hover,
        }
    }
}

/// User-selectable application theme.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeMode {
    Light,
    Dark,
}

/// Named color theme. Windows Light/Dark stay aligned with Explorer; the rest
/// map Zed's shipped One / Ayu / Gruvbox palettes onto SuperExplorer slots.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColorTheme {
    #[default]
    FollowWindows,
    WindowsLight,
    WindowsDark,
    OneDark,
    OneLight,
    AyuDark,
    AyuMirage,
    GruvboxDark,
}

impl ColorTheme {
    pub const ALL: [Self; 8] = [
        Self::FollowWindows,
        Self::WindowsLight,
        Self::WindowsDark,
        Self::OneDark,
        Self::OneLight,
        Self::AyuDark,
        Self::AyuMirage,
        Self::GruvboxDark,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::FollowWindows => "follow-windows",
            Self::WindowsLight => "windows-light",
            Self::WindowsDark => "windows-dark",
            Self::OneDark => "one-dark",
            Self::OneLight => "one-light",
            Self::AyuDark => "ayu-dark",
            Self::AyuMirage => "ayu-mirage",
            Self::GruvboxDark => "gruvbox-dark",
        }
    }

    pub const fn persisted_id(self) -> Option<&'static str> {
        match self {
            Self::FollowWindows => None,
            other => Some(other.id()),
        }
    }

    pub const fn label_key(self) -> &'static str {
        match self {
            Self::FollowWindows => "settings-theme-follow-windows",
            Self::WindowsLight => "settings-theme-windows-light",
            Self::WindowsDark => "settings-theme-windows-dark",
            Self::OneDark => "settings-theme-one-dark",
            Self::OneLight => "settings-theme-one-light",
            Self::AyuDark => "settings-theme-ayu-dark",
            Self::AyuMirage => "settings-theme-ayu-mirage",
            Self::GruvboxDark => "settings-theme-gruvbox-dark",
        }
    }

    pub const fn follows_windows(self) -> bool {
        matches!(self, Self::FollowWindows)
    }

    pub const fn resolved(self, windows_dark: bool) -> Self {
        match self {
            Self::FollowWindows if windows_dark => Self::WindowsDark,
            Self::FollowWindows => Self::WindowsLight,
            other => other,
        }
    }

    pub const fn appearance(self) -> ThemeMode {
        match self {
            Self::FollowWindows | Self::WindowsLight | Self::OneLight => ThemeMode::Light,
            Self::WindowsDark
            | Self::OneDark
            | Self::AyuDark
            | Self::AyuMirage
            | Self::GruvboxDark => ThemeMode::Dark,
        }
    }

    pub const fn appearance_with_windows(self, windows_dark: bool) -> ThemeMode {
        self.resolved(windows_dark).appearance()
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.id() == id)
    }

    pub const fn tokens(self) -> ThemeTokens {
        match self {
            Self::FollowWindows | Self::WindowsLight => ThemeTokens::light(),
            Self::WindowsDark => ThemeTokens::dark(),
            Self::OneDark => ThemeTokens::zed_one_dark(),
            Self::OneLight => ThemeTokens::zed_one_light(),
            Self::AyuDark => ThemeTokens::zed_ayu_dark(),
            Self::AyuMirage => ThemeTokens::zed_ayu_mirage(),
            Self::GruvboxDark => ThemeTokens::zed_gruvbox_dark(),
        }
    }

    pub const fn tokens_with_windows(self, windows_dark: bool) -> ThemeTokens {
        self.resolved(windows_dark).tokens()
    }

    pub const fn swatch(self) -> Rgba8 {
        self.tokens().colors.accent
    }
}

const fn hex(rgb: u32) -> Rgba8 {
    Rgba8::opaque(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
    )
}

/// Windows semantic system colors used when high contrast is active.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SystemColorRole {
    Window,
    WindowText,
    ButtonFace,
    GrayText,
    Highlight,
    HighlightText,
    Hotlight,
}

/// Complete high-contrast mapping without assuming fixed RGB values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HighContrastMappings {
    pub surface: SystemColorRole,
    pub subtle_surface: SystemColorRole,
    pub control_fill: SystemColorRole,
    pub control_hover: SystemColorRole,
    pub control_pressed: SystemColorRole,
    pub selected_active: SystemColorRole,
    pub selected_text: SystemColorRole,
    pub selected_inactive: SystemColorRole,
    pub divider: SystemColorRole,
    pub text_primary: SystemColorRole,
    pub text_secondary: SystemColorRole,
    pub text_disabled: SystemColorRole,
    pub focus: SystemColorRole,
    pub danger: SystemColorRole,
    pub accent: SystemColorRole,
    pub toolbar_fill: SystemColorRole,
    pub address_fill: SystemColorRole,
    pub search_fill: SystemColorRole,
    pub row_hover: SystemColorRole,
    pub file_row_hover: SystemColorRole,
    pub file_row_selected_active: SystemColorRole,
    pub file_row_selected_inactive: SystemColorRole,
    pub file_row_focus_outline: SystemColorRole,
    pub file_row_selected_text: SystemColorRole,
    pub menu_fill: SystemColorRole,
    pub caption_hover: SystemColorRole,
}

impl HighContrastMappings {
    pub const WINDOWS: Self = Self {
        surface: SystemColorRole::Window,
        subtle_surface: SystemColorRole::Window,
        control_fill: SystemColorRole::ButtonFace,
        control_hover: SystemColorRole::Highlight,
        control_pressed: SystemColorRole::Highlight,
        selected_active: SystemColorRole::Highlight,
        selected_text: SystemColorRole::HighlightText,
        selected_inactive: SystemColorRole::ButtonFace,
        divider: SystemColorRole::WindowText,
        text_primary: SystemColorRole::WindowText,
        text_secondary: SystemColorRole::WindowText,
        text_disabled: SystemColorRole::GrayText,
        focus: SystemColorRole::Highlight,
        danger: SystemColorRole::Hotlight,
        accent: SystemColorRole::Highlight,
        toolbar_fill: SystemColorRole::ButtonFace,
        address_fill: SystemColorRole::Window,
        search_fill: SystemColorRole::Window,
        row_hover: SystemColorRole::Highlight,
        file_row_hover: SystemColorRole::Highlight,
        file_row_selected_active: SystemColorRole::Highlight,
        file_row_selected_inactive: SystemColorRole::ButtonFace,
        file_row_focus_outline: SystemColorRole::WindowText,
        file_row_selected_text: SystemColorRole::HighlightText,
        menu_fill: SystemColorRole::ButtonFace,
        caption_hover: SystemColorRole::Highlight,
    };

    pub const fn get(self, slot: SemanticColorSlot) -> SystemColorRole {
        match slot {
            SemanticColorSlot::Surface => self.surface,
            SemanticColorSlot::SubtleSurface => self.subtle_surface,
            SemanticColorSlot::ControlFill => self.control_fill,
            SemanticColorSlot::ControlHover => self.control_hover,
            SemanticColorSlot::ControlPressed => self.control_pressed,
            SemanticColorSlot::SelectedActive => self.selected_active,
            SemanticColorSlot::SelectedText => self.selected_text,
            SemanticColorSlot::SelectedInactive => self.selected_inactive,
            SemanticColorSlot::Divider => self.divider,
            SemanticColorSlot::TextPrimary => self.text_primary,
            SemanticColorSlot::TextSecondary => self.text_secondary,
            SemanticColorSlot::TextDisabled => self.text_disabled,
            SemanticColorSlot::Focus => self.focus,
            SemanticColorSlot::Danger => self.danger,
            SemanticColorSlot::Accent => self.accent,
            SemanticColorSlot::ToolbarFill => self.toolbar_fill,
            SemanticColorSlot::AddressFill => self.address_fill,
            SemanticColorSlot::SearchFill => self.search_fill,
            SemanticColorSlot::RowHover => self.row_hover,
            SemanticColorSlot::FileRowHover => self.file_row_hover,
            SemanticColorSlot::FileRowSelectedActive => self.file_row_selected_active,
            SemanticColorSlot::FileRowSelectedInactive => self.file_row_selected_inactive,
            SemanticColorSlot::FileRowFocusOutline => self.file_row_focus_outline,
            SemanticColorSlot::FileRowSelectedText => self.file_row_selected_text,
            SemanticColorSlot::MenuFill => self.menu_fill,
            SemanticColorSlot::CaptionHover => self.caption_hover,
        }
    }
}

/// All theme data injected at the Explorer root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThemeTokens {
    pub mode: ThemeMode,
    pub colors: SemanticColors,
    pub high_contrast: HighContrastMappings,
    pub high_contrast_active: bool,
}

impl ThemeTokens {
    pub const fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            colors: SemanticColors {
                surface: Rgba8::opaque(255, 255, 255),
                subtle_surface: Rgba8::opaque(232, 232, 232),
                control_fill: Rgba8::opaque(253, 253, 253),
                control_hover: Rgba8::opaque(248, 248, 248),
                control_pressed: Rgba8::opaque(240, 240, 240),
                selected_active: Rgba8::opaque(0, 120, 212),
                selected_text: Rgba8::opaque(255, 255, 255),
                selected_inactive: Rgba8::opaque(240, 240, 240),
                divider: Rgba8::opaque(214, 214, 214),
                text_primary: Rgba8::opaque(26, 26, 26),
                text_secondary: Rgba8::opaque(90, 90, 90),
                text_disabled: Rgba8::opaque(158, 158, 158),
                focus: Rgba8::opaque(0, 120, 212),
                danger: Rgba8::opaque(196, 43, 28),
                accent: Rgba8::opaque(0, 120, 212),
                toolbar_fill: Rgba8::opaque(248, 248, 248),
                address_fill: Rgba8::opaque(253, 253, 253),
                search_fill: Rgba8::opaque(253, 253, 253),
                row_hover: Rgba8::opaque(245, 245, 245),
                file_row_hover: Rgba8::opaque(229, 243, 255),
                file_row_selected_active: Rgba8::opaque(204, 232, 255),
                file_row_selected_inactive: Rgba8::opaque(240, 240, 240),
                file_row_focus_outline: Rgba8::opaque(0, 0, 0),
                file_row_selected_text: Rgba8::opaque(26, 26, 26),
                menu_fill: Rgba8::opaque(249, 249, 249),
                caption_hover: Rgba8::opaque(224, 224, 224),
            },
            high_contrast: HighContrastMappings::WINDOWS,
            high_contrast_active: false,
        }
    }

    pub const fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            colors: SemanticColors {
                surface: Rgba8::opaque(32, 32, 32),
                subtle_surface: Rgba8::opaque(39, 39, 39),
                control_fill: Rgba8::opaque(45, 45, 45),
                control_hover: Rgba8::opaque(58, 58, 58),
                control_pressed: Rgba8::opaque(69, 69, 69),
                selected_active: Rgba8::opaque(0, 78, 140),
                selected_text: Rgba8::opaque(255, 255, 255),
                selected_inactive: Rgba8::opaque(59, 59, 59),
                divider: Rgba8::opaque(63, 63, 63),
                text_primary: Rgba8::opaque(255, 255, 255),
                text_secondary: Rgba8::opaque(199, 199, 199),
                text_disabled: Rgba8::opaque(119, 119, 119),
                focus: Rgba8::opaque(96, 205, 255),
                danger: Rgba8::opaque(255, 153, 164),
                accent: Rgba8::opaque(96, 205, 255),
                toolbar_fill: Rgba8::opaque(39, 39, 39),
                address_fill: Rgba8::opaque(45, 45, 45),
                search_fill: Rgba8::opaque(45, 45, 45),
                row_hover: Rgba8::opaque(47, 47, 47),
                file_row_hover: Rgba8::opaque(47, 47, 47),
                file_row_selected_active: Rgba8::opaque(0, 78, 140),
                file_row_selected_inactive: Rgba8::opaque(59, 59, 59),
                file_row_focus_outline: Rgba8::opaque(96, 205, 255),
                file_row_selected_text: Rgba8::opaque(255, 255, 255),
                menu_fill: Rgba8::opaque(44, 44, 44),
                caption_hover: Rgba8::opaque(58, 58, 58),
            },
            high_contrast: HighContrastMappings::WINDOWS,
            high_contrast_active: false,
        }
    }

    const fn zed(
        mode: ThemeMode,
        surface: u32,
        subtle: u32,
        control: u32,
        hover: u32,
        pressed: u32,
        selected: u32,
        divider: u32,
        text: u32,
        muted: u32,
        disabled: u32,
        accent: u32,
        danger: u32,
        toolbar: u32,
        selected_text: u32,
        row_selected_text: u32,
    ) -> Self {
        Self {
            mode,
            colors: SemanticColors {
                surface: hex(surface),
                subtle_surface: hex(subtle),
                control_fill: hex(control),
                control_hover: hex(hover),
                control_pressed: hex(pressed),
                selected_active: hex(accent),
                selected_text: hex(selected_text),
                selected_inactive: hex(selected),
                divider: hex(divider),
                text_primary: hex(text),
                text_secondary: hex(muted),
                text_disabled: hex(disabled),
                focus: hex(accent),
                danger: hex(danger),
                accent: hex(accent),
                toolbar_fill: hex(toolbar),
                address_fill: hex(control),
                search_fill: hex(control),
                row_hover: hex(hover),
                file_row_hover: hex(hover),
                file_row_selected_active: hex(selected),
                file_row_selected_inactive: hex(pressed),
                file_row_focus_outline: hex(accent),
                file_row_selected_text: hex(row_selected_text),
                menu_fill: hex(subtle),
                caption_hover: hex(hover),
            },
            high_contrast: HighContrastMappings::WINDOWS,
            high_contrast_active: false,
        }
    }

    /// Zed One Dark (`assets/themes/one/one.json`).
    pub const fn zed_one_dark() -> Self {
        Self::zed(
            ThemeMode::Dark,
            0x282c33,
            0x2f343e,
            0x2e343e,
            0x363c46,
            0x454a56,
            0x454a56,
            0x464b57,
            0xdce0e5,
            0xa9afbc,
            0x878a98,
            0x74ade8,
            0xd07277,
            0x282c33,
            0xffffff,
            0xdce0e5,
        )
    }

    /// Zed One Light (`assets/themes/one/one.json`).
    pub const fn zed_one_light() -> Self {
        Self::zed(
            ThemeMode::Light,
            0xfafafa,
            0xebebec,
            0xebebec,
            0xdfdfe0,
            0xcacaca,
            0xcacaca,
            0xc9c9ca,
            0x242529,
            0x58585a,
            0x7e8086,
            0x5c78e2,
            0xd36151,
            0xfafafa,
            0xffffff,
            0x242529,
        )
    }

    /// Zed Ayu Dark (`assets/themes/ayu/ayu.json`).
    pub const fn zed_ayu_dark() -> Self {
        Self::zed(
            ThemeMode::Dark,
            0x0d1016,
            0x1f2127,
            0x1f2127,
            0x2d2f34,
            0x3e4043,
            0x3e4043,
            0x3f4043,
            0xbfbdb6,
            0x8a8986,
            0x696a6a,
            0x5ac1fe,
            0xef7177,
            0x0d1016,
            0x0d1016,
            0xbfbdb6,
        )
    }

    /// Zed Ayu Mirage (`assets/themes/ayu/ayu.json`).
    pub const fn zed_ayu_mirage() -> Self {
        Self::zed(
            ThemeMode::Dark,
            0x242835,
            0x353944,
            0x353944,
            0x43464f,
            0x53565d,
            0x53565d,
            0x53565d,
            0xcccac2,
            0x9a9a98,
            0x7b7d7f,
            0x72cffe,
            0xf18779,
            0x242835,
            0x242835,
            0xcccac2,
        )
    }

    /// Zed Gruvbox Dark (`assets/themes/gruvbox/gruvbox.json`).
    pub const fn zed_gruvbox_dark() -> Self {
        Self::zed(
            ThemeMode::Dark,
            0x282828,
            0x3a3735,
            0x3a3735,
            0x494340,
            0x5b524c,
            0x5b524c,
            0x5b534d,
            0xfbf1c7,
            0xc5b597,
            0x998b78,
            0x83a598,
            0xfb4a35,
            0x282828,
            0x282828,
            0xfbf1c7,
        )
    }

    /// Resolves every visual slot through the active Windows high-contrast
    /// system-color table. The mode remains light/dark-neutral because the
    /// operating system, rather than the application's theme toggle, owns it.
    pub fn windows_high_contrast(resolve: impl Fn(SystemColorRole) -> Rgba8) -> Self {
        let mapping = HighContrastMappings::WINDOWS;
        Self {
            mode: ThemeMode::Light,
            colors: SemanticColors {
                surface: resolve(mapping.surface),
                subtle_surface: resolve(mapping.subtle_surface),
                control_fill: resolve(mapping.control_fill),
                control_hover: resolve(mapping.control_hover),
                control_pressed: resolve(mapping.control_pressed),
                selected_active: resolve(mapping.selected_active),
                selected_text: resolve(mapping.selected_text),
                selected_inactive: resolve(mapping.selected_inactive),
                divider: resolve(mapping.divider),
                text_primary: resolve(mapping.text_primary),
                text_secondary: resolve(mapping.text_secondary),
                text_disabled: resolve(mapping.text_disabled),
                focus: resolve(mapping.focus),
                danger: resolve(mapping.danger),
                accent: resolve(mapping.accent),
                toolbar_fill: resolve(mapping.toolbar_fill),
                address_fill: resolve(mapping.address_fill),
                search_fill: resolve(mapping.search_fill),
                row_hover: resolve(mapping.row_hover),
                file_row_hover: resolve(mapping.file_row_hover),
                file_row_selected_active: resolve(mapping.file_row_selected_active),
                file_row_selected_inactive: resolve(mapping.file_row_selected_inactive),
                file_row_focus_outline: resolve(mapping.file_row_focus_outline),
                file_row_selected_text: resolve(mapping.file_row_selected_text),
                menu_fill: resolve(mapping.menu_fill),
                caption_hover: resolve(mapping.caption_hover),
            },
            high_contrast: mapping,
            high_contrast_active: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ColorTheme, Rgba8, SemanticColorSlot, SemanticColors, SystemColorRole, ThemeMode,
        ThemeTokens,
    };

    const DISTINCT_CONTRACT_COLORS: SemanticColors = SemanticColors {
        surface: Rgba8::opaque(1, 0, 0),
        subtle_surface: Rgba8::opaque(2, 0, 0),
        control_fill: Rgba8::opaque(3, 0, 0),
        control_hover: Rgba8::opaque(4, 0, 0),
        control_pressed: Rgba8::opaque(5, 0, 0),
        selected_active: Rgba8::opaque(6, 0, 0),
        selected_text: Rgba8::opaque(7, 0, 0),
        selected_inactive: Rgba8::opaque(8, 0, 0),
        divider: Rgba8::opaque(9, 0, 0),
        text_primary: Rgba8::opaque(10, 0, 0),
        text_secondary: Rgba8::opaque(11, 0, 0),
        text_disabled: Rgba8::opaque(12, 0, 0),
        focus: Rgba8::opaque(13, 0, 0),
        danger: Rgba8::opaque(14, 0, 0),
        accent: Rgba8::opaque(15, 0, 0),
        toolbar_fill: Rgba8::opaque(16, 0, 0),
        address_fill: Rgba8::opaque(17, 0, 0),
        search_fill: Rgba8::opaque(18, 0, 0),
        row_hover: Rgba8::opaque(19, 0, 0),
        file_row_hover: Rgba8::opaque(20, 0, 0),
        file_row_selected_active: Rgba8::opaque(21, 0, 0),
        file_row_selected_inactive: Rgba8::opaque(22, 0, 0),
        file_row_focus_outline: Rgba8::opaque(23, 0, 0),
        file_row_selected_text: Rgba8::opaque(24, 0, 0),
        menu_fill: Rgba8::opaque(25, 0, 0),
        caption_hover: Rgba8::opaque(26, 0, 0),
    };

    #[test]
    fn semantic_color_contract_contains_every_required_slot_once() {
        assert_eq!(SemanticColorSlot::ALL.len(), 26);
        for (index, slot) in SemanticColorSlot::ALL.into_iter().enumerate() {
            assert_eq!(
                DISTINCT_CONTRACT_COLORS.get(slot).red,
                u8::try_from(index + 1).expect("contract index fits in u8")
            );
        }
    }

    #[test]
    fn color_themes_cover_windows_and_five_zed_palettes() {
        assert_eq!(ColorTheme::ALL.len(), 8);
        assert_eq!(ColorTheme::default(), ColorTheme::FollowWindows);
        assert_eq!(ColorTheme::FollowWindows.persisted_id(), None);
        assert_eq!(
            ColorTheme::FollowWindows.tokens_with_windows(false),
            ThemeTokens::light()
        );
        assert_eq!(
            ColorTheme::FollowWindows.tokens_with_windows(true),
            ThemeTokens::dark()
        );
        assert_eq!(
            ColorTheme::FollowWindows.appearance_with_windows(true),
            ThemeMode::Dark
        );
        assert_eq!(ColorTheme::WindowsLight.tokens(), ThemeTokens::light());
        assert_eq!(ColorTheme::WindowsDark.tokens(), ThemeTokens::dark());
        assert_eq!(ColorTheme::WindowsLight.appearance(), ThemeMode::Light);
        assert_eq!(ColorTheme::OneLight.appearance(), ThemeMode::Light);
        for theme in [
            ColorTheme::WindowsDark,
            ColorTheme::OneDark,
            ColorTheme::AyuDark,
            ColorTheme::AyuMirage,
            ColorTheme::GruvboxDark,
        ] {
            assert_eq!(theme.appearance(), ThemeMode::Dark);
        }
        for theme in ColorTheme::ALL {
            assert_eq!(ColorTheme::from_id(theme.id()), Some(theme));
            assert_eq!(
                theme.tokens_with_windows(false).mode,
                theme.appearance_with_windows(false)
            );
        }
        assert_eq!(ColorTheme::from_id("not-a-theme"), None);
        assert_ne!(
            ColorTheme::OneDark.tokens().colors.surface,
            ThemeTokens::dark().colors.surface
        );
        assert_ne!(
            ColorTheme::AyuDark.tokens().colors.accent,
            ColorTheme::GruvboxDark.tokens().colors.accent
        );
        assert_ne!(
            ColorTheme::OneLight.tokens().colors.accent,
            ThemeTokens::light().colors.accent
        );
    }

    #[test]
    fn light_and_dark_define_every_semantic_slot_independently() {
        let light = ThemeTokens::light();
        let dark = ThemeTokens::dark();
        for slot in SemanticColorSlot::ALL {
            if slot != SemanticColorSlot::SelectedText {
                assert_ne!(light.colors.get(slot), dark.colors.get(slot));
            }
        }
        assert_ne!(
            dark.colors.surface.red,
            u8::MAX - light.colors.surface.red,
            "dark palette must not be generated by channel inversion"
        );
    }

    #[test]
    fn high_contrast_mapping_uses_windows_semantic_roles_for_every_slot() {
        let mappings = ThemeTokens::light().high_contrast;
        for slot in SemanticColorSlot::ALL {
            let role = mappings.get(slot);
            assert!(matches!(
                role,
                SystemColorRole::Window
                    | SystemColorRole::WindowText
                    | SystemColorRole::ButtonFace
                    | SystemColorRole::GrayText
                    | SystemColorRole::Highlight
                    | SystemColorRole::HighlightText
                    | SystemColorRole::Hotlight
            ));
        }
        assert_eq!(
            mappings.get(SemanticColorSlot::SelectedActive),
            SystemColorRole::Highlight
        );
        assert_eq!(
            mappings.get(SemanticColorSlot::TextDisabled),
            SystemColorRole::GrayText
        );
        assert_eq!(
            mappings.get(SemanticColorSlot::FileRowSelectedActive),
            SystemColorRole::Highlight
        );
        assert_eq!(
            mappings.get(SemanticColorSlot::FileRowFocusOutline),
            SystemColorRole::WindowText
        );
        assert_eq!(
            mappings.get(SemanticColorSlot::FileRowSelectedText),
            SystemColorRole::HighlightText
        );
    }

    #[test]
    fn high_contrast_palette_resolves_system_roles_without_alpha_only_states() {
        let palette = ThemeTokens::windows_high_contrast(|role| match role {
            SystemColorRole::Window | SystemColorRole::HighlightText => Rgba8::opaque(0, 0, 0),
            SystemColorRole::WindowText => Rgba8::opaque(255, 255, 255),
            SystemColorRole::ButtonFace => Rgba8::opaque(32, 32, 32),
            SystemColorRole::GrayText => Rgba8::opaque(128, 128, 128),
            SystemColorRole::Highlight => Rgba8::opaque(255, 255, 0),
            SystemColorRole::Hotlight => Rgba8::opaque(0, 255, 255),
        });
        assert_eq!(palette.colors.surface, Rgba8::opaque(0, 0, 0));
        assert_eq!(palette.colors.text_primary, Rgba8::opaque(255, 255, 255));
        assert_ne!(palette.colors.selected_active, palette.colors.surface);
        assert_ne!(
            palette.colors.file_row_selected_active,
            palette.colors.file_row_selected_text
        );
        assert_ne!(palette.colors.text_disabled, palette.colors.text_primary);
        assert!(
            SemanticColorSlot::ALL
                .into_iter()
                .all(|slot| palette.colors.get(slot).alpha == u8::MAX)
        );
    }
}
