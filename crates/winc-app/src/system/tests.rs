//! `system` 的测试：远端主机上的路径不交给本机的程序。

use std::path::PathBuf;

use super::*;

#[test]
fn files_on_a_remote_host_are_not_handed_to_local_programs() {
    let target = winc_backend::Target::new("devbox").unwrap();
    let file = winc_backend::virtual_path(&target, b"/home/alice/notes.md");
    let refused = |result: io::Result<()>| {
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Unsupported);
    };
    refused(open_with_default_app(&file));
    refused(open_in_browser(&file));
    refused(reveal_in_file_manager(&file));
    refused(move_to_trash(&file));
    refused(open_terminal(file.parent().unwrap(), None));
}

#[test]
fn a_folder_in_a_wsl_distro_opens_a_terminal_inside_the_distro() {
    // 没有指定终端程序：进入发行版和目录，不以网络路径作为 `cmd.exe` 的当前目录。
    let dir = Path::new(r"\\wsl.localhost\Ubuntu-26.04\home\me\project");
    let (args, cwd) = windows_terminal(dir, None);
    assert_eq!(
        args,
        ["wsl.exe", "-d", "Ubuntu-26.04", "--cd", "/home/me/project"]
    );
    assert_eq!(cwd, None);

    // 指定了终端程序，或目录不在发行版中：仍然在该目录下启动。
    let (args, cwd) = windows_terminal(dir, Some("wt.exe"));
    assert_eq!((args, cwd), (vec!["wt.exe".to_owned()], Some(dir)));
    let local = Path::new(r"C:\code\project");
    let (args, cwd) = windows_terminal(local, None);
    assert_eq!((args, cwd), (vec!["cmd.exe".to_owned()], Some(local)));
}

#[test]
fn wsl_removals_are_batched_per_distro_and_keep_input_order() {
    let paths = vec![
        PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\a"),
        PathBuf::from(r"C:\local\file.txt"),
        PathBuf::from(r"\\WSL$\ubuntu\home\me\05-links"),
        PathBuf::from(r"\\wsl.localhost\Debian\tmp\b"),
    ];
    let mut wsl_calls: Vec<(String, Vec<String>)> = Vec::new();
    let mut other_calls: Vec<PathBuf> = Vec::new();

    let results = remove_many_with(
        paths.clone(),
        true,
        |distro, batch| {
            wsl_calls.push((distro.to_owned(), batch.to_vec()));
            batch
                .iter()
                .map(|p| {
                    if p.ends_with("05-links") {
                        Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
                    } else {
                        Ok(())
                    }
                })
                .collect()
        },
        |path| {
            other_calls.push(path.to_path_buf());
            Ok(())
        },
    );

    assert_eq!(
        wsl_calls,
        vec![
            (
                "Ubuntu".to_owned(),
                vec!["/home/me/a".to_owned(), "/home/me/05-links".to_owned()],
            ),
            ("Debian".to_owned(), vec!["/tmp/b".to_owned()]),
        ]
    );
    assert_eq!(other_calls, vec![PathBuf::from(r"C:\local\file.txt")]);
    assert_eq!(results.len(), paths.len());
    assert_eq!(results[0].0, paths[0]);
    assert!(results[0].1.is_ok());
    assert_eq!(results[1].0, paths[1]);
    assert!(results[1].1.is_ok());
    assert_eq!(results[2].0, paths[2]);
    assert_eq!(
        results[2].1.as_ref().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(results[3].0, paths[3]);
    assert!(results[3].1.is_ok());
}
