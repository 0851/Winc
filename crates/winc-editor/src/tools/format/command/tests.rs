//! 格式化命令拆分的测试：按空白与引号拆参数、`~/` 展开，以及占位符展开后仍是同一个参数。

use super::*;

#[test]
fn placeholders_stay_one_argument() {
    let file = Path::new("/tmp/有 空格/it's $(x).rs");
    assert_eq!(
        expand("--stdin-filepath={file}", file, None, None),
        OsString::from("--stdin-filepath=/tmp/有 空格/it's $(x).rs")
    );
    assert_eq!(expand("{rust-edition}", file, None, Some("2024")), "2024");
    assert_eq!(expand("{rust-edition}", file, None, None), "2021");
    assert_eq!(expand("{a: .b}", file, None, None), "{a: .b}");
    assert_eq!(
        expand("{file}:{file}", Path::new("a"), None, None),
        OsString::from("a:a")
    );
    let temp = Path::new("/tmp/.winc 1.fs");
    assert_eq!(
        expand("--out={temp-file}", file, Some(temp), None),
        OsString::from("--out=/tmp/.winc 1.fs")
    );
    assert_eq!(expand("{temp-file}", file, None, None), "{temp-file}");
}

#[test]
fn winc_dir_expands_in_program_and_arguments_for_local_tools() {
    let dir = winc_dir()
        .expect("the test executable has a parent directory")
        .into_os_string()
        .into_string()
        .expect("the test directory is UTF-8");
    let mut args = vec![
        "{winc-dir}/bin/formatter".to_owned(),
        format!("--config={{winc-dir}}/config.toml"),
        "{file}".to_owned(),
    ];
    expand_winc_dir(&mut args, &ToolPlace::Local).unwrap();
    assert_eq!(
        args,
        [
            format!("{dir}/bin/formatter"),
            format!("--config={dir}/config.toml"),
            "{file}".to_owned()
        ]
    );
}

#[test]
fn winc_dir_is_rejected_for_remote_tools_and_left_alone_when_unused() {
    let remote = ToolPlace::Remote(winc_backend::Target::new("user@host").unwrap());
    let mut args = vec!["{winc-dir}/bin/formatter".to_owned()];
    let error = expand_winc_dir(&mut args, &remote).unwrap_err();
    assert!(matches!(error, FormatError::Failed(_)));
    assert_eq!(args, ["{winc-dir}/bin/formatter"]);

    let mut plain = vec!["formatter".to_owned(), "--write".to_owned()];
    expand_winc_dir(&mut plain, &remote).unwrap();
    assert_eq!(plain, ["formatter", "--write"]);
}
