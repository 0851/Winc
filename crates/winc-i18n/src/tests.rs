//! `winc-i18n` 的测试：语言包与目录的一致性、各语言的参数相同、消息的格式化，以及 `t!` 调用与
//! 语言包的对应。
//!
//! 语言包的检查直接调用 crate 内的私有函数，因此测试写在 crate 内部。

use std::collections::{BTreeMap, BTreeSet};

use fluent_syntax::ast;

use super::*;
use crate::locale::posix_name;

/// 一个语言包中每条消息的 id 和它引用的参数名。
type Messages = BTreeMap<String, BTreeSet<String>>;

/// 收集 `pattern` 中引用的参数名。
fn pattern_vars(pattern: &ast::Pattern<&str>, vars: &mut BTreeSet<String>) {
    for element in &pattern.elements {
        if let ast::PatternElement::Placeable { expression } = element {
            expression_vars(expression, vars);
        }
    }
}

/// 收集 `expression` 中引用的参数名，包括选择表达式各分支中的引用。
fn expression_vars(expression: &ast::Expression<&str>, vars: &mut BTreeSet<String>) {
    match expression {
        ast::Expression::Select { selector, variants } => {
            inline_vars(selector, vars);
            for variant in variants {
                pattern_vars(&variant.value, vars);
            }
        }
        ast::Expression::Inline(inline) => inline_vars(inline, vars),
    }
}

/// 收集行内表达式 `inline` 中引用的参数名。
fn inline_vars(inline: &ast::InlineExpression<&str>, vars: &mut BTreeSet<String>) {
    match inline {
        ast::InlineExpression::VariableReference { id } => {
            vars.insert(id.name.to_owned());
        }
        ast::InlineExpression::FunctionReference { arguments, .. } => {
            for argument in &arguments.positional {
                inline_vars(argument, vars);
            }
            for argument in &arguments.named {
                inline_vars(&argument.value, vars);
            }
        }
        ast::InlineExpression::Placeable { expression } => expression_vars(expression, vars),
        _ => {}
    }
}

/// 解析 `locale` 的语言包，返回每个文件中的消息。
fn messages(locale: Locale) -> BTreeMap<&'static str, Messages> {
    catalog::sources(locale)
        .map(|(file, source)| {
            let resource = fluent_syntax::parser::parse(source)
                .unwrap_or_else(|(_, errors)| panic!("{}/{file}.ftl：{errors:?}", locale.tag()));
            // 每条消息记录默认值中引用的参数名，选择表达式各分支中的引用也算在内。
            let mut messages = Messages::new();
            for entry in resource.body {
                if let ast::Entry::Message(message) = entry {
                    let mut vars = BTreeSet::new();
                    if let Some(value) = &message.value {
                        pattern_vars(value, &mut vars);
                    }
                    messages.insert(message.id.name.to_owned(), vars);
                }
            }
            (file, messages)
        })
        .collect()
}

#[test]
fn every_message_formats_without_errors() {
    for locale in Locale::ALL {
        let bundle = bundle(locale);
        for messages in messages(locale).values() {
            for (id, vars) in messages {
                // 每个参数分别以单数（1）和复数（3）代入，覆盖选择表达式的各分支；
                // `$platform` 和查找时一样总是带上，三种系统都试一遍。
                for (n, platform) in [1, 2]
                    .into_iter()
                    .flat_map(|n| ["macos", "windows", "linux"].map(|platform| (n, platform)))
                {
                    let mut args = FluentArgs::new();
                    for var in vars {
                        args.set(var.as_str(), n);
                    }
                    args.set("platform", platform);
                    let pattern = bundle.get_message(id).and_then(|m| m.value());
                    let pattern =
                        pattern.unwrap_or_else(|| panic!("{}：{id} 没有值", locale.tag()));
                    let mut errors = Vec::new();
                    let text = bundle.format_pattern(pattern, Some(&args), &mut errors);
                    assert!(errors.is_empty(), "{}：{id}：{errors:?}", locale.tag());
                    assert!(!text.trim().is_empty(), "{}：{id} 为空", locale.tag());
                }
            }
        }
    }
}

#[test]
fn chinese_tags_pick_the_script_matching_locale() {
    assert_eq!(Locale::matching("zh-Hans-CN"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh_TW"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("en-GB"), Some(Locale::EnUs));
    assert_eq!(Locale::matching("fr-FR"), None);
    for tag in ["zh-Hant", "zh-Hant-HK", "zh-HK", "zh-TW", "yue-Hant-HK"] {
        assert!(Locale::is_traditional_chinese(tag), "{tag}");
    }
    for tag in ["zh", "zh-CN", "zh-Hans-HK", "ja"] {
        assert!(!Locale::is_traditional_chinese(tag), "{tag}");
    }
}

#[test]
fn external_locale_overrides_known_keys_and_falls_back_for_missing_ones() {
    let _guard = LocaleGuard::new();
    assert_eq!(
        LocaleChoice::from_key("pt_br"),
        Some(LocaleChoice::Custom("pt-BR".to_owned()))
    );
    assert_eq!(
        LocaleChoice::from_key("zh-CN"),
        Some(LocaleChoice::Fixed(Locale::ZhCn))
    );
    assert_eq!(LocaleChoice::from_key("not a locale!!!"), None);

    let sources = vec![(
        "common.ftl".to_owned(),
        "common-cancel = Cancelar\n".to_owned(),
    )];
    set_external_locale("pt-BR", "Português (Brasil)", &sources).unwrap();
    assert_eq!(external_tag().as_deref(), Some("pt-BR"));
    assert_eq!(t!("common-cancel"), "Cancelar");
    // 外部语言包缺少的消息回退到内置英文。
    assert_eq!(lookup_active("common-save", None), "Save");

    set_locale(Locale::EnUs);
    assert_eq!(external_tag(), None);
    assert_eq!(t!("common-cancel"), "Cancel");
}

#[test]
fn matching_handles_regions_scripts_and_macos_suffixes() {
    assert_eq!(Locale::matching("zh-CN"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh-SG"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh-MO"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh-Hans-TW"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh-Hant-CN"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("yue"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh-Latn"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("zh_CN"), Some(Locale::ZhCn));
    assert_eq!(Locale::matching("en_US@rg=cnzzzz"), Some(Locale::EnUs));
    assert_eq!(Locale::matching("EN-us"), Some(Locale::EnUs));
    assert_eq!(Locale::matching(""), None);
    assert_eq!(Locale::matching("C"), None);
    assert_eq!(Locale::matching("POSIX"), None);
    assert_eq!(Locale::matching("ja-JP"), None);
}

#[test]
fn locale_metadata_stays_consistent_with_the_choice_list() {
    assert_eq!(Locale::COUNT, Locale::ALL.len());
    let mut tags = BTreeSet::new();
    let mut names = BTreeSet::new();
    for (index, locale) in Locale::ALL.into_iter().enumerate() {
        assert_eq!(locale.index(), index);
        assert!(tags.insert(locale.tag()), "重复的语言标签 {}", locale.tag());
        assert!(names.insert(locale.native_name()));
        assert!(!locale.native_name().is_empty());
    }
    assert_eq!(Locale::ALL.map(Locale::tag), ["zh-CN", "en-US"]);
    assert_eq!(Locale::SOURCE, Locale::ZhCn);
    assert_eq!(Locale::FALLBACK, Locale::EnUs);
    assert!(Locale::ALL.contains(&Locale::SOURCE));
    assert!(Locale::ALL.contains(&Locale::FALLBACK));

    assert_eq!(LocaleChoice::ALL.len(), Locale::COUNT + 1);
    assert_eq!(LocaleChoice::default(), LocaleChoice::Auto);
    let choices = LocaleChoice::ALL;
    let keys: BTreeSet<_> = choices.iter().map(LocaleChoice::key).collect();
    assert_eq!(keys.len(), LocaleChoice::ALL.len());
}

#[test]
fn locale_choice_round_trips_its_config_key() {
    for choice in LocaleChoice::ALL {
        assert_eq!(LocaleChoice::from_key(choice.key()), Some(choice));
    }
    for key in ["", "9", "not a locale!"] {
        assert_eq!(LocaleChoice::from_key(key), None, "{key}");
    }
    assert_eq!(
        LocaleChoice::from_key("zh-cn"),
        Some(LocaleChoice::Fixed(Locale::ZhCn))
    );
    assert_eq!(
        LocaleChoice::from_key("EN-us"),
        Some(LocaleChoice::Fixed(Locale::EnUs))
    );
    for (key, tag) in [("zh", "zh"), ("fr_fr", "fr-FR"), ("zh_Hant", "zh-Hant")] {
        assert_eq!(
            LocaleChoice::from_key(key),
            Some(LocaleChoice::Custom(tag.to_owned()))
        );
    }
}

#[test]
fn locale_choice_resolves_fixed_locales_and_auto() {
    for locale in Locale::ALL {
        assert_eq!(LocaleChoice::Fixed(locale).resolve(), locale);
    }
    // Auto 的结果随系统变化，但必须是受支持的语言之一。
    assert!(Locale::ALL.contains(&LocaleChoice::Auto.resolve()));
}

#[test]
fn system_preference_picks_the_first_supported_language() {
    assert_eq!(Locale::preferred(["fr-FR", "zh-TW", "en-GB"]), Locale::ZhCn);
    assert_eq!(Locale::preferred(["ja-JP", "en_US", "zh-CN"]), Locale::EnUs);
    assert_eq!(Locale::preferred(["fr-FR", "ja-JP"]), Locale::FALLBACK);
    assert_eq!(Locale::preferred(Vec::<&str>::new()), Locale::FALLBACK);
    assert!(Locale::ALL.contains(&Locale::system()));
}

#[test]
fn posix_names_include_the_region_only_when_present() {
    assert_eq!(posix_name("zh_CN"), Some("zh_CN".to_owned()));
    assert_eq!(posix_name("zh_CN@euro"), Some("zh_CN".to_owned()));
    assert_eq!(posix_name("en_US@rg=cnzzzz"), Some("en_US".to_owned()));
    assert_eq!(posix_name("zh-TW"), Some("zh_TW".to_owned()));
    assert_eq!(posix_name("en"), None);
    assert_eq!(posix_name("C"), None);
    assert_eq!(posix_name("!!"), None);
    // 系统没有首选语言或首选语言不含地区时结果可以为空，否则应带一个地区。
    if let Some(posix) = Locale::system_posix() {
        assert_eq!(posix.matches('_').count(), 1, "{posix}");
    }
}

#[test]
fn terminal_environment_precedence_and_encoding_suffixes() {
    let env = |entries: &'static [(&'static str, &'static str)]| {
        move |key: &str| {
            entries
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        }
    };
    assert_eq!(
        Locale::terminal_from(env(&[
            ("LC_ALL", "zh_CN.UTF-8"),
            ("LC_MESSAGES", "en_US.UTF-8"),
            ("LANG", "en_US.UTF-8"),
        ])),
        Locale::ZhCn
    );
    assert_eq!(
        Locale::terminal_from(env(&[
            ("LC_ALL", ""),
            ("LC_MESSAGES", "zh_TW.UTF-8"),
            ("LANG", "en_US.UTF-8"),
        ])),
        Locale::ZhCn
    );
    assert_eq!(
        Locale::terminal_from(env(&[("LANG", "en_GB.UTF-8")])),
        Locale::EnUs
    );
    assert_eq!(
        Locale::terminal_from(env(&[("LANG", "en_US@rg=cnzzzz")])),
        Locale::EnUs
    );
    assert_eq!(
        Locale::terminal_from(env(&[("LANG", "C")])),
        Locale::FALLBACK
    );
    assert_eq!(
        Locale::terminal_from(env(&[("LANG", "POSIX")])),
        Locale::FALLBACK
    );
    assert_eq!(
        Locale::terminal_from(env(&[("LANG", "fr_FR.UTF-8")])),
        Locale::system()
    );
    assert_eq!(Locale::terminal_from(env(&[])), Locale::system());
    assert!(Locale::ALL.contains(&Locale::terminal()));

    assert_eq!(Locale::from_environment(None), Locale::system());
    assert_eq!(Locale::from_environment(Some("zh_CN.UTF-8")), Locale::ZhCn);
    assert_eq!(
        Locale::from_environment(Some("zh_HK.UTF-8@foo")),
        Locale::ZhCn
    );
    assert_eq!(Locale::from_environment(Some("C")), Locale::FALLBACK);
    assert_eq!(
        Locale::from_environment(Some("POSIX.UTF-8")),
        Locale::FALLBACK
    );
    assert_eq!(Locale::from_environment(Some("fr_FR")), Locale::system());
    assert_eq!(Locale::from_environment(Some("")), Locale::system());
}

static LOCALE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 语言是进程级状态：串行化切换测试，退出时恢复进入测试前的内置语言。
struct LocaleGuard {
    previous: Locale,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl LocaleGuard {
    fn new() -> Self {
        let lock = LOCALE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self {
            previous: locale(),
            _lock: lock,
        }
    }
}

impl Drop for LocaleGuard {
    fn drop(&mut self) {
        set_locale(self.previous);
    }
}

fn trash_words() -> (&'static str, &'static str) {
    (
        if PLATFORM == "windows" {
            "Recycle Bin"
        } else {
            "Trash"
        },
        if PLATFORM == "macos" {
            "废纸篓"
        } else {
            "回收站"
        },
    )
}

#[test]
fn current_locale_switches_messages_and_slots_cache_each_language() {
    let _guard = LocaleGuard::new();
    let (en, zh) = trash_words();
    let slot = Slot::new();
    set_locale(Locale::EnUs);
    assert_eq!(locale(), Locale::EnUs);
    assert_eq!(slot.get("common-trash"), en);
    assert_eq!(slot.get("common-trash"), en);
    assert_eq!(format("common-trash", &FluentArgs::new()), en);
    assert_eq!(t!("common-trash"), en);

    set_locale(Locale::ZhCn);
    assert_eq!(locale(), Locale::ZhCn);
    assert_eq!(slot.get("common-trash"), zh);
    assert_eq!(t!("common-deleted-item", name = "a.txt"), "已删除：a.txt");

    set_locale(Locale::EnUs);
    assert_eq!(slot.get("common-trash"), en);
}

#[test]
fn missing_messages_use_builtin_fallback_or_return_the_id() {
    let _guard = LocaleGuard::new();
    let sources = [(
        "git.ftl".to_owned(),
        "git-history-clear = 關閉歷史面板\n".to_owned(),
    )];
    set_external_locale("zh-Hant", "繁體中文", &sources).unwrap();
    assert_eq!(locale(), Locale::ZhCn);
    assert_eq!(t!("git-history-clear"), "關閉歷史面板");
    assert_eq!(
        t!("git-history-file-group", name = "a.rs"),
        "File History · a.rs"
    );
    assert_eq!(lookup_active("no-such-message", None), "no-such-message");

    set_locale(Locale::ZhCn);
    assert_eq!(t!("git-history-clear"), "关闭历史面板");
    assert_eq!(
        t!("git-history-file-group", name = "a.rs"),
        "文件历史 · a.rs"
    );
    assert_eq!(lookup_active("no-such-message", None), "no-such-message");
}

#[test]
fn lookup_selects_the_platform_word_and_substitutes_arguments() {
    let _guard = LocaleGuard::new();
    let (en, zh) = trash_words();
    set_locale(Locale::EnUs);
    assert_eq!(t!("common-trash"), en);
    assert_eq!(
        t!("common-trash-confirm-item", name = "a.txt"),
        format!("Move “a.txt” to the {en}?")
    );
    set_locale(Locale::ZhCn);
    assert_eq!(t!("common-trash"), zh);
    assert_eq!(t!("common-deleted-item", name = "a.txt"), "已删除：a.txt");
}

#[test]
fn lookup_applies_plural_rules_to_number_arguments() {
    let _guard = LocaleGuard::new();
    let (en, zh) = trash_words();
    set_locale(Locale::EnUs);
    assert_eq!(
        t!("common-trash-moved-items", count = 1),
        format!("Moved 1 item to the {en}")
    );
    assert_eq!(
        t!("common-trash-moved-items", count = 3),
        format!("Moved 3 items to the {en}")
    );
    set_locale(Locale::ZhCn);
    assert_eq!(
        t!("common-trash-moved-items", count = 1),
        format!("已将 1 项移到{zh}")
    );
}
