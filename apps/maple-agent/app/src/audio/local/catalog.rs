//! TinyASR runtime packs at c2e03f26442ab2e4b9e14c3919a85eede2f86d84.
//! Each entry uses a decoder code reported by Models::langs(). Prefer the
//! dedicated Persian and Bengali packs and the original English pack.
//! Endonyms stay the same across interface translations.
use super::Asset;

const AM: Asset = Asset {
    name: "am.tzf.gz",
    bytes: 36_730_123,
    sha256: "51a75b6df8bdc1b1d220015c5a9849499dfe63b8e1c59b7e9d4fa5777f6bb827",
};
const AR: Asset = Asset {
    name: "ar.tzf.gz",
    bytes: 31_288_207,
    sha256: "5fe1ead077de58c3ad899b9ca8f25bf64797872ca8f8a380d41a8ed927e8cbb4",
};
const BE: Asset = Asset {
    name: "be.tzf.gz",
    bytes: 36_771_925,
    sha256: "550c75a2e67f7d9a8f9a294a30d174ea3d4e6823035ce7905581f034c406f744",
};
const BG_SR_HR_BS_SL_MK: Asset = Asset {
    name: "bg-sr-hr-bs-sl-mk.tzf.gz",
    bytes: 36_792_926,
    sha256: "633afa5ce0d5f8395bf340c40d74135e8c688e9039d7a29b2f3793ceb1fe55a9",
};
const BN: Asset = Asset {
    name: "bn.tzf.gz",
    bytes: 35_834_382,
    sha256: "acf676cdf33b97072f83224a5af7af105f1a4d86d7e448b6a4afc5d387cba791",
};
const EL: Asset = Asset {
    name: "el.tzf.gz",
    bytes: 35_845_004,
    sha256: "d3f8672c1908d2bcc34c92ee33b32ea89deea0c0e94559b923d5b4a7f3cc2361",
};
const EN_ES_IT_PT: Asset = Asset {
    name: "en-es-it-pt.tzf.gz",
    bytes: 32_201_841,
    sha256: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
};
const EN_KM: Asset = Asset {
    name: "en-km.tzf.gz",
    bytes: 30_127_841,
    sha256: "3c967ecf85208ef859f8610084df306b844f01a82f072aeda1413f960774d590",
};
const EN_RU_UK: Asset = Asset {
    name: "en-ru-uk.tzf.gz",
    bytes: 33_400_935,
    sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
};
const FA: Asset = Asset {
    name: "fa.tzf.gz",
    bytes: 35_815_700,
    sha256: "aaec798b1752cac92070a21f76ade1eb5773d118990345006f92891978a81514",
};
const FR_DE: Asset = Asset {
    name: "fr-de.tzf.gz",
    bytes: 32_274_593,
    sha256: "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226",
};
const GU_BN_PA_SI_OR_AS: Asset = Asset {
    name: "gu-bn-pa-si-or-as.tzf.gz",
    bytes: 38_290_793,
    sha256: "5199fb8981ed019731d7baa1b078043607814b9c10ee76f0ef741a4583d9c83d",
};
const HE: Asset = Asset {
    name: "he.tzf.gz",
    bytes: 37_799_563,
    sha256: "dcda824d137c690816796803af6dfccaab82beb3a1d9387e446803b12aa2d365",
};
const HI_MR_UR: Asset = Asset {
    name: "hi-mr-ur.tzf.gz",
    bytes: 31_845_599,
    sha256: "5f537351717b1770462a9d5b5c073e02a8f861b7610afcf517f7b7127cff3840",
};
const HU_FI_ET: Asset = Asset {
    name: "hu-fi-et.tzf.gz",
    bytes: 37_774_766,
    sha256: "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353",
};
const ID_MS: Asset = Asset {
    name: "id-ms.tzf.gz",
    bytes: 31_307_751,
    sha256: "6182c427226c7ac59e92690fb86cde8414eba8ecb41af1d048bfb19d0e552756",
};
const JA: Asset = Asset {
    name: "ja.tzf.gz",
    bytes: 38_764_152,
    sha256: "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7",
};
const KA_HY: Asset = Asset {
    name: "ka-hy.tzf.gz",
    bytes: 36_813_389,
    sha256: "28977ea8f4dae34968e1bc8f717dc8c34773fdbad97e5991c4fa369e22e5d73b",
};
const KK_KY: Asset = Asset {
    name: "kk-ky.tzf.gz",
    bytes: 37_766_871,
    sha256: "8cebf29c2f128fbbeed46a93681f47303dc80d0418a723671ba56fe2c2da1f06",
};
const KO: Asset = Asset {
    name: "ko.tzf.gz",
    bytes: 37_771_646,
    sha256: "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0",
};
const KU: Asset = Asset {
    name: "ku.tzf.gz",
    bytes: 36_787_172,
    sha256: "9036cad19914bbdef6e57e75632c397bfea8a38fa2c247ac07098deb73e4b04a",
};
const LT_LV: Asset = Asset {
    name: "lt-lv.tzf.gz",
    bytes: 36_807_639,
    sha256: "908d833e27a77289c20ff114b9567e45836d33eb7b79af037df649906b7d6991",
};
const MN: Asset = Asset {
    name: "mn.tzf.gz",
    bytes: 36_715_471,
    sha256: "4ad0c074a4996f2e7de27a96504b5967fb53dc218b1c701c7c7b34d87f50f295",
};
const MY: Asset = Asset {
    name: "my.tzf.gz",
    bytes: 35_838_550,
    sha256: "d0deec7b8c745e5f66424c3b98e745d300b0c5f881372a040216dfcbdffda7ce",
};
const NL_SV_NO_DA_IS_AF: Asset = Asset {
    name: "nl-sv-no-da-is-af.tzf.gz",
    bytes: 38_278_216,
    sha256: "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234",
};
const PL_CS_SK: Asset = Asset {
    name: "pl-cs-sk.tzf.gz",
    bytes: 31_813_790,
    sha256: "571550b959e5214de3d8426db75cf108eda63bb532795200c32f0838fbb91849",
};
const RO_SQ: Asset = Asset {
    name: "ro-sq.tzf.gz",
    bytes: 36_809_390,
    sha256: "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91",
};
const TA_TE_KN_ML: Asset = Asset {
    name: "ta-te-kn-ml.tzf.gz",
    bytes: 38_749_394,
    sha256: "650a602c38c3472f0edc7aed79419fa059dc1b8887dc2e49e2333503add04853",
};
const TG: Asset = Asset {
    name: "tg.tzf.gz",
    bytes: 36_742_404,
    sha256: "33eaf337b15c98673606e8865be06aa5847c329aed16fd623ac80cdf46592785",
};
const TH_LO: Asset = Asset {
    name: "th-lo.tzf.gz",
    bytes: 36_804_890,
    sha256: "eb8454822468b5d6b84846cd51ad92b1714278d435cefb818f8b43de68916e5c",
};
const TK: Asset = Asset {
    name: "tk.tzf.gz",
    bytes: 36_778_359,
    sha256: "17c8a03f92f6a80f3d20536fea81b685b8fe801f7b2226c767cf0f27fb27c967",
};
const TR_AZ: Asset = Asset {
    name: "tr-az.tzf.gz",
    bytes: 31_313_514,
    sha256: "84120b4649fa4d0d44888ef149d03cac9e4cdfd895d3dd17739f07cc63c85f67",
};
const TT_BA: Asset = Asset {
    name: "tt-ba.tzf.gz",
    bytes: 37_754_690,
    sha256: "ef115fb5378a2dfed47504c39383fb64a57561fdc417044e1732a2959b7feb7c",
};
const UZ: Asset = Asset {
    name: "uz.tzf.gz",
    bytes: 34_192_850,
    sha256: "525696fb30a35ca5adb5615faec55553f451b9c2aa5401b33fa15bec2ae833b6",
};
const VI: Asset = Asset {
    name: "vi.tzf.gz",
    bytes: 36_794_081,
    sha256: "3181dd5e2382c447fb09e204b90dd43f5cf93d44dab32ee20bb2b162cee139bb",
};
const YUE: Asset = Asset {
    name: "yue.tzf.gz",
    bytes: 39_728_127,
    sha256: "8e7cce5aed5c546930259bb7f0eb5073b72194c2a403775b5b30e00c32fec29e",
};
const ZH: Asset = Asset {
    name: "zh.tzf.gz",
    bytes: 37_248_441,
    sha256: "5c381dab6ed388ac485c957835e3fe0d67edaebf00c98163b0666dabab478eea",
};

#[derive(Clone, Copy)]
pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    pub(super) pack: &'static Asset,
}

const fn language(code: &'static str, name: &'static str, pack: &'static Asset) -> Language {
    Language { code, name, pack }
}

// Put the four interface languages first, then the other native names.
pub const LANGUAGES: &[Language] = &[
    language("en", "English", &EN_RU_UK),
    language("es", "Español", &EN_ES_IT_PT),
    language("de", "Deutsch", &FR_DE),
    language("ko", "한국어", &KO),
    language("af", "Afrikaans", &NL_SV_NO_DA_IS_AF),
    language("az", "Azərbaycanca", &TR_AZ),
    language("id", "Bahasa Indonesia", &ID_MS),
    language("ms", "Bahasa Melayu", &ID_MS),
    language("bs", "Bosanski", &BG_SR_HR_BS_SL_MK),
    language("da", "Dansk", &NL_SV_NO_DA_IS_AF),
    language("et", "Eesti", &HU_FI_ET),
    language("fr", "Français", &FR_DE),
    language("hr", "Hrvatski", &BG_SR_HR_BS_SL_MK),
    language("it", "Italiano", &EN_ES_IT_PT),
    language("ku-Kurmanji", "Kurdî (Kurmancî)", &KU),
    language("lv", "Latviešu", &LT_LV),
    language("lt", "Lietuvių", &LT_LV),
    language("hu", "Magyar", &HU_FI_ET),
    language("nl", "Nederlands", &NL_SV_NO_DA_IS_AF),
    language("no-Bokmål", "Norsk bokmål", &NL_SV_NO_DA_IS_AF),
    language("no-Nynorsk", "Norsk nynorsk", &NL_SV_NO_DA_IS_AF),
    language("uz-Latin-Russian", "Oʻzbekcha (lotin + русский)", &UZ),
    language("uz-Latn", "Oʻzbekcha (lotin)", &UZ),
    language("pl", "Polski", &PL_CS_SK),
    language("pt", "Português", &EN_ES_IT_PT),
    language("ro", "Română", &RO_SQ),
    language("sq", "Shqip", &RO_SQ),
    language("sk", "Slovenčina", &PL_CS_SK),
    language("sl", "Slovenščina", &BG_SR_HR_BS_SL_MK),
    language("sr_latn", "Srpski (latinica)", &BG_SR_HR_BS_SL_MK),
    language("fi", "Suomi", &HU_FI_ET),
    language("sv", "Svenska", &NL_SV_NO_DA_IS_AF),
    language("vi", "Tiếng Việt", &VI),
    language("tk", "Türkmençe", &TK),
    language("tr", "Türkçe", &TR_AZ),
    language("is", "Íslenska", &NL_SV_NO_DA_IS_AF),
    language("cs", "Čeština", &PL_CS_SK),
    language("el", "Ελληνικά", &EL),
    language("ba", "Башҡортса", &TT_BA),
    language("be", "Беларуская", &BE),
    language("bg", "Български", &BG_SR_HR_BS_SL_MK),
    language("ky", "Кыргызча", &KK_KY),
    language("mk", "Македонски", &BG_SR_HR_BS_SL_MK),
    language("mn", "Монгол", &MN),
    language("ru", "Русский", &EN_RU_UK),
    language("sr", "Српски (ћирилица)", &BG_SR_HR_BS_SL_MK),
    language("tt", "Татарча", &TT_BA),
    language("tg", "Тоҷикӣ", &TG),
    language("uk", "Українська", &EN_RU_UK),
    language("uz-Cyrl", "Ўзбекча (кирилл)", &UZ),
    language("kk", "Қазақша", &KK_KY),
    language("hy", "Հայերեն", &KA_HY),
    language("he", "עברית", &HE),
    language("ur", "اردو", &HI_MR_UR),
    language("ar", "العربية", &AR),
    language("ar-DZ", "العربية (الجزائر)", &AR),
    language("ar-Gulf", "العربية (الخليج)", &AR),
    language("ar-SD", "العربية (السودان)", &AR),
    language("ar-Levantine", "العربية (الشام)", &AR),
    language("ar-IQ", "العربية (العراق)", &AR),
    language("ar-MA", "العربية (المغرب)", &AR),
    language("ar-YE", "العربية (اليمن)", &AR),
    language("ar-TN", "العربية (تونس)", &AR),
    language("ar-LY", "العربية (ليبيا)", &AR),
    language("ar-EG", "العربية (مصر)", &AR),
    language("ar-MR", "العربية (موريتانيا)", &AR),
    language("fa", "فارسی", &FA),
    language("ku-Sorani", "کوردی (سۆرانی)", &KU),
    language("mr", "मराठी", &HI_MR_UR),
    language("mr-Deva", "मराठी (देवनागरी)", &HI_MR_UR),
    language("hi", "हिन्दी", &HI_MR_UR),
    language("hi-Deva", "हिन्दी (देवनागरी)", &HI_MR_UR),
    language("as", "অসমীয়া", &GU_BN_PA_SI_OR_AS),
    language("bn", "বাংলা", &BN),
    language("pa", "ਪੰਜਾਬੀ", &GU_BN_PA_SI_OR_AS),
    language("gu", "ગુજરાતી", &GU_BN_PA_SI_OR_AS),
    language("or", "ଓଡ଼ିଆ", &GU_BN_PA_SI_OR_AS),
    language("ta", "தமிழ்", &TA_TE_KN_ML),
    language("te", "తెలుగు", &TA_TE_KN_ML),
    language("kn", "ಕನ್ನಡ", &TA_TE_KN_ML),
    language("ml", "മലയാളം", &TA_TE_KN_ML),
    language("si", "සිංහල", &GU_BN_PA_SI_OR_AS),
    language("th", "ไทย", &TH_LO),
    language("lo", "ລາວ", &TH_LO),
    language("my", "မြန်မာ", &MY),
    language("ka", "ქართული", &KA_HY),
    language("am", "አማርኛ", &AM),
    language("km", "ខ្មែរ", &EN_KM),
    language("zh-Hans", "中文 (简体)", &ZH),
    language("zh-Hant", "中文 (繁體)", &ZH),
    language("ja", "日本語", &JA),
    language("ja-Hira", "日本語 (ひらがな)", &JA),
    language("ja-Kana", "日本語 (カタカナ)", &JA),
    language("yue", "粵語", &YUE),
];

pub fn find(code: &str) -> Option<Language> {
    LANGUAGES.iter().copied().find(|l| l.code == code)
}

// Unlike the interface locale, do not restrict OS matching to translated UI languages.
fn resolve(locale: &str) -> Language {
    let locale = locale.to_ascii_lowercase();
    let tag = locale
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-");
    let mut parts = tag.split('-');
    let base = parts.next().unwrap_or_default();
    let has = |part: &str| parts.clone().take_while(|p| p.len() > 1).any(|p| p == part);
    let code = match base {
        "zh" if has("yue") => "yue",
        "zh" if has("hant") || (!has("hans") && (has("tw") || has("hk") || has("mo"))) => "zh-Hant",
        "zh" => "zh-Hans",
        "sr" if has("latn") || locale.ends_with("@latin") => "sr_latn",
        "uz" if has("cyrl") || locale.ends_with("@cyrillic") => "uz-Cyrl",
        "uz" => "uz-Latn",
        "nb" | "no" => "no-Bokmål",
        "nn" => "no-Nynorsk",
        "ckb" => "ku-Sorani",
        "ku" if has("arab") || has("iq") || has("ir") => "ku-Sorani",
        "ku" | "kmr" => "ku-Kurmanji",
        "iw" => "he",
        "in" => "id",
        "ar" if ["lb", "jo", "sy", "ps"].iter().any(|r| has(r)) => "ar-Levantine",
        "ar" if ["ae", "bh", "kw", "om", "qa", "sa"].iter().any(|r| has(r)) => "ar-Gulf",
        "ar" => {
            if let Some(language) = LANGUAGES.iter().find(|l| {
                l.code
                    .strip_prefix("ar-")
                    .is_some_and(|region| has(&region.to_ascii_lowercase()))
            }) {
                return *language;
            }
            "ar"
        }
        _ => base,
    };
    find(code).unwrap_or(LANGUAGES[0])
}

pub fn selected(preference: Option<&str>) -> Language {
    static SYSTEM: std::sync::LazyLock<Language> =
        std::sync::LazyLock::new(|| resolve(&sys_locale::get_locale().unwrap_or_default()));
    preference.and_then(find).unwrap_or_else(|| *SYSTEM)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dictation_locale_uses_the_system_language_and_script() {
        for (locale, expected) in [
            ("es_MX.UTF-8", "es"),
            ("de-AT", "de"),
            ("fr-CA", "fr"),
            ("ko-KR", "ko"),
            ("zh_TW", "zh-Hant"),
            ("zh-Hans-HK", "zh-Hans"),
            ("sr-Latn-RS", "sr_latn"),
            ("sr_RS.UTF-8@Latin", "sr_latn"),
            ("uz_UZ@CYRILLIC", "uz-Cyrl"),
            ("ar-EG", "ar-EG"),
            ("uz-Cyrl", "uz-Cyrl"),
            ("nb-NO", "no-Bokmål"),
            ("nn", "no-Nynorsk"),
            ("ckb", "ku-Sorani"),
            ("C", "en"),
            ("xx", "en"),
        ] {
            assert_eq!(resolve(locale).code, expected, "{locale}");
        }
        assert_eq!(selected(Some("sr_latn")).code, "sr_latn");
        assert_eq!(selected(Some("../missing")).code, selected(None).code);
    }

    #[test]
    fn dictation_catalog_has_distinct_choices_and_shared_packs() {
        use std::collections::HashSet;
        let mut codes = HashSet::new();
        let mut packs = HashSet::new();
        for language in LANGUAGES {
            assert!(codes.insert(language.code));
            assert!(!language.name.is_empty());
            let pack = language.pack;
            assert!(pack.name.ends_with(".tzf.gz") && !pack.name.contains('/'));
            assert!(
                pack.bytes > 0
                    && pack.sha256.len() == 64
                    && pack.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            );
            packs.insert(pack.sha256);
        }
        assert_eq!(codes.len(), 94);
        assert_eq!(packs.len(), 37);
        assert_eq!(
            selected(Some("it")).pack.name,
            selected(Some("es")).pack.name
        );
        assert_ne!(
            selected(Some("it")).pack.name,
            selected(Some("en")).pack.name
        );
    }
}
