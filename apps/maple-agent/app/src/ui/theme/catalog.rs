//! Registry for both Appearance galleries. Order here is display order.
//! The numeric IDs are independent of position. The string IDs are what
//! Maple writes to settings. Keep translation keys literal for the catalog
//! checker and migrations outside the list of available choices.

use super::Artwork::{Scene, Wallpaper};
use super::materials::{ENAMEL_MATERIAL, GILDED_MATERIAL, MECHA_MATERIAL, TITANIUM_MATERIAL};
use super::{Appearance, Theme, palettes, scene};

// Graphite is the zero-initialized fallback. The legacy preference put
// System first, then Cloud before Graphite. Preserve both numberings.
const fn preference_id(slot: u8) -> u8 {
    match slot {
        0 => 2,
        1 => 1,
        n => n + 1,
    }
}

macro_rules! catalog {
    ($($appearance:ident {
        $($name:ident ($slot:literal) => $palette:ident, $slug:literal, $label:literal,
            $artwork:expr, $material:expr;)+
    })+) => {
        const COUNT: usize = [$($($slug,)+)+].len();

        /// A resolved, concrete palette. Also used by the atomic color lookup.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u8)]
        pub enum PaletteId {
            $($($name = $slot,)+)+
        }

        impl PaletteId {
            pub const ALL: [Self; COUNT] = {
                let mut all = [Self::Dark; COUNT];
                $($(all[$slot] = Self::$name;)+)+
                all
            };

            pub(super) fn from_u8(value: u8) -> Self {
                Self::ALL.get(value as usize).copied().unwrap_or(Self::Dark)
            }

            pub const fn theme(self) -> &'static Theme {
                match self {
                    $($(Self::$name => {
                        static THEME: Theme = Theme {
                            id: $slug,
                            appearance: Appearance::$appearance,
                            artwork: $artwork,
                            material: $material,
                            colors: palettes::$palette.colors,
                            chart: palettes::$palette.chart,
                        };
                        &THEME
                    },)+)+
                }
            }
        }

        /// Saved selections from the single-preference format can include
        /// System. Modern gallery slots accept only concrete palettes.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u8)]
        pub enum Preference {
            System = 0,
            $($($name = preference_id($slot),)+)+
        }

        impl Preference {
            #[cfg(test)]
            pub const ALL: [Self; COUNT + 1] = {
                let mut all = [Self::System; COUNT + 1];
                $($(all[Self::$name as usize] = Self::$name;)+)+
                all
            };

            pub fn parse(value: &str) -> Self {
                match value {
                    "cloud" => Self::Light,
                    "graphite" => Self::Dark,
                    "copper" => Self::Carbon,
                    "brass" => Self::Gilded,
                    $($($slug => Self::$name,)+)+
                    _ => Self::System,
                }
            }

            pub const fn fixed_palette(self) -> Option<PaletteId> {
                match self {
                    Self::System => None,
                    $($(Self::$name => Some(PaletteId::$name),)+)+
                }
            }

            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::System => "system",
                    $($(Self::$name => $slug,)+)+
                }
            }

            pub const fn i18n_key(self) -> &'static str {
                match self {
                    Self::System => "settings-theme-label-system",
                    $($(Self::$name => $label,)+)+
                }
            }
        }

        impl Appearance {
            pub const fn choices(self) -> &'static [Preference] {
                match self {
                    $(Self::$appearance => &[$(Preference::$name,)+],)+
                }
            }
        }
    };
}

catalog! {
    Light {
        Light(1) => CLOUD, "light", "settings-theme-label-light",
            Wallpaper("themes/cloud.png"), None;
        Mecha(2) => MECHA, "mecha", "settings-theme-label-mecha",
            Wallpaper("themes/mecha.png"), Some(&MECHA_MATERIAL);
        Titanium(4) => TITANIUM, "titanium", "settings-theme-label-titanium",
            Wallpaper("themes/titanium.png"), Some(&TITANIUM_MATERIAL);
        ChristmasLight(12) => CHRISTMAS_LIGHT, "christmas-light", "settings-theme-label-christmas-light",
            Wallpaper("themes/christmas-light.png"), None;
        Sakura(15) => SAKURA, "sakura", "settings-theme-label-sakura",
            Scene(&scene::SAKURA), None;
    }
    Dark {
        Dark(0) => GRAPHITE, "dark", "settings-theme-label-dark",
            Wallpaper("themes/graphite.png"), None;
        Carbon(3) => CARBON, "carbon", "settings-theme-label-carbon",
            Wallpaper("themes/carbon.png"), None;
        Dracula(5) => DRACULA, "dracula", "settings-theme-label-dracula",
            Wallpaper("themes/dracula.png"), None;
        Patina(6) => PATINA, "patina", "settings-theme-label-patina",
            Wallpaper("themes/patina.png"), None;
        Steel(7) => STEEL, "steel", "settings-theme-label-steel",
            Wallpaper("themes/steel.png"), None;
        Olive(8) => OLIVE, "olive", "settings-theme-label-olive",
            Wallpaper("themes/olive.png"), None;
        Enamel(9) => ENAMEL, "enamel", "settings-theme-label-enamel",
            Wallpaper("themes/enamel.png"), Some(&ENAMEL_MATERIAL);
        Gilded(10) => GILDED, "gilded", "settings-theme-label-gilded",
            Wallpaper("themes/gilded.png"), Some(&GILDED_MATERIAL);
        Christmas(11) => CHRISTMAS, "christmas", "settings-theme-label-christmas",
            Wallpaper("themes/christmas.png"), None;
        WinterVillage(13) => WINTER_VILLAGE, "winter-village", "settings-theme-label-winter-village",
            Scene(&scene::WINTER_VILLAGE), None;
        MidnightTokyo(14) => MIDNIGHT_TOKYO, "midnight-tokyo", "settings-theme-label-midnight-tokyo",
            Scene(&scene::TOKYO), None;
    }
}

#[cfg(test)]
impl Preference {
    pub(super) const fn is_finish(self) -> bool {
        !matches!(self, Self::System | Self::Light | Self::Dark)
    }

    pub(super) fn from_u8(value: u8) -> Self {
        Self::ALL
            .get(value as usize)
            .copied()
            .unwrap_or(Self::System)
    }
}
