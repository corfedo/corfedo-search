use super::*;
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn real_git_invokes_escaped_credential_helper() {
    let root = tempfile::tempdir().unwrap();
    for (name, username) in [
        ("ordinary", "x-access-token"),
        ("with spaces", "account name"),
        ("with'quote", "user@example.com=x"),
    ] {
        let parent = root.path().join(name);
        std::fs::create_dir(&parent).unwrap();
        let secret = parent.join("credential");
        let helper = parent.join("credential-helper");
        let credential = BasicCredential {
            username,
            password: "fixture-token",
        };
        write_credential(&secret, &helper, credential)
            .await
            .unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&secret).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(format!("{credential:?}"), "BasicCredential { [redacted] }");
        let cancel = CancellationToken::new();
        let args = GitArgs {
            root: &parent,
            helper: Some(&helper),
            secret: &secret,
            index: None,
            ca_bundle: None,
            deadline: tokio::time::Instant::now() + Duration::from_secs(10),
            cancel: &cancel,
        };
        let mut child = args
            .command()
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(b"protocol=https\nhost=fixture.invalid\n\n")
            .await
            .unwrap();
        drop(input);
        let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.lines()
                .any(|line| line == format!("username={username}"))
        );
        assert!(text.lines().any(|line| line == "password=fixture-token"));
    }
}

#[tokio::test]
async fn credential_values_with_control_characters_are_rejected_before_writing() {
    let root = tempfile::tempdir().unwrap();
    for (username, password) in [
        ("", "p"),
        ("u", ""),
        ("u\nhost=evil", "p"),
        ("u", "p\npassword=x"),
        ("u", "p\0"),
    ] {
        let secret = root.path().join("credential");
        let helper = root.path().join("credential-helper");
        assert!(
            write_credential(&secret, &helper, BasicCredential { username, password })
                .await
                .is_err()
        );
        assert!(!secret.exists() && !helper.exists());
    }
}
