//! Exercise the real CLI and native actions in disposable repositories.
use super::*;
use std::fs;
use std::path::Path;
use std::process::Command;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn repo(root: &Path, name: &str) -> Result<PathBuf> {
    let dir = root.join(name);
    fs::create_dir(&dir)?;
    git(&dir, &["init", "-q"])?;
    fs::write(dir.join("search"), "initial\n")?;
    git(&dir, &["add", "."])?;
    git(&dir, &["commit", "-qm", "initial"])?;
    Ok(dir)
}

fn demo(root: &Path) -> Result<(PathBuf, State)> {
    let dir = repo(root, "app with spaces")?;
    let session =
        crate::bridge::prepare(Some(&dir), &root.join("team"), &["api".into(), "ui".into()])?;
    fs::write(session.join("api/search"), "reviewed\n")?;
    fs::write(session.join("ui/panel"), "private\n")?;
    let opened = crate::bridge::prepare(None, &session, &[])?;
    let mut state = State::new(Client::new(opened)?);
    state.sync = true;
    state.initialize();
    Ok((dir, state))
}

#[test]
#[ignore = "requires LITZE_BIN from mise run desktop-check"]
fn desktop_two_rounds() -> Result {
    let tmp = tempfile::tempdir()?;
    let (dir, mut state) = demo(tmp.path())?;
    let other = repo(tmp.path(), "design")?;
    fs::write(other.join("search"), "uncommitted")?;
    state.toggle_agent("api");
    state.borrowing = true;
    state.from = ["../design", "search", "assets/icon"].map(TextEdit::new);
    state.name = TextEdit::new("first");
    state.freeze();
    let id = state.seen().ok_or("no diff")?.to_owned();
    assert!(state.client.diff("first", &"0".repeat(64)).is_err());
    assert!(state.client.apply("first", &"0".repeat(64)).is_err());
    assert!(state.client.diff("first", &id)?.contains("assets/icon"));
    state.arm(Write::Apply);
    assert!(state.cancel());
    assert_eq!(fs::read(dir.join("search"))?, b"initial\n");
    state.arm(Write::Apply);
    state.diff = DiffView::Loading {
        review: "first".into(),
    };
    state.finish(Done {
        job: Job::Refresh,
        result: Ok(String::new()),
        patch: None,
        next: None,
        status: Some(Err("busy".into())),
    });
    assert!(matches!(state.diff, DiffView::Failed { .. }));
    assert!(state.confirm.is_none());
    state.arm(Write::Apply);
    assert!(state.confirm.is_none());
    fs::write(state.client.path().join("api/search"), "next\n")?;
    state.refresh();
    assert_eq!(state.seen(), Some(id.as_str()));
    assert_eq!(state.review().ok_or("no review")?.changed_since, ["api"]);
    state.arm(Write::Apply);
    state.confirm();
    assert_eq!(fs::read(dir.join("search"))?, b"reviewed\n");
    assert_eq!(fs::read(dir.join("assets/icon"))?, b"initial\n");
    assert!(!dir.join("panel").exists());
    assert_eq!(git(&dir, &["diff", "--cached", "--name-only"])?, "");
    git(&dir, &["add", "."])?;
    git(&dir, &["commit", "-qm", "land first"])?;
    state.refresh();
    state.arm(Write::Apply);
    assert!(state.confirm.is_none());
    state.next = TextEdit::new("round2");
    state.after = TextEdit::new("first");
    state.advance();
    assert!(state.client.path().ends_with("round2"));
    assert_eq!(fs::read(state.client.path().join("api/search"))?, b"next\n");
    assert_eq!(
        fs::read(state.client.path().join("ui/panel"))?,
        b"private\n"
    );
    assert_eq!(
        fs::read(tmp.path().join("team/reviews/first/search"))?,
        b"reviewed\n"
    );
    Ok(())
}

#[test]
#[ignore = "requires LITZE_BIN and a Rune GPU adapter"]
fn click_through_review() -> Result {
    if !rune::render::Gpu::test_adapter_available() {
        return Ok(());
    }
    let tmp = tempfile::tempdir()?;
    let (dir, state) = demo(tmp.path())?;
    let script = tmp.path().join("events.json");
    let tree = tmp.path().join("tree.json");
    fs::write(
        &script,
        r#"[
        {"t":0.0,"type":"click","key":"agent-api"},
        {"t":0.1,"type":"click","key":"review-name"},
        {"t":0.2,"type":"type","text":"first"},
        {"t":0.65,"type":"click","key":"freeze"},
        {"t":1.1,"type":"click","key":"arm"},
        {"t":1.55,"type":"click","key":"confirm-cancel"},
        {"t":2.0,"type":"click","key":"arm"},
        {"t":2.45,"type":"click","key":"confirm-go"}
    ]"#,
    )?;
    let spec = AppSpec::new("Litze", (1280., 820.), init_unused, view::view);
    App::new(spec)
        .init(move || state)
        .args([
            "--script".into(),
            script.display().to_string(),
            "--tree".into(),
            tree.display().to_string(),
        ])
        .try_run()?;
    assert_eq!(
        fs::read(tmp.path().join("team/reviews/first/search"))?,
        b"reviewed\n"
    );
    assert_eq!(fs::read(dir.join("search"))?, b"reviewed\n");
    assert!(!dir.join("panel").exists());
    Ok(())
}

#[test]
#[ignore = "requires LITZE_BIN from mise run desktop-check"]
fn switching_reviews_while_refreshing_loads_last_choice() -> Result {
    let tmp = tempfile::tempdir()?;
    let (_, mut state) = demo(tmp.path())?;
    for (name, agent) in [("one", "api"), ("two", "ui")] {
        state.picked.clear();
        state.toggle_agent(agent);
        state.name = TextEdit::new(name);
        state.freeze();
        assert!(state.seen().is_some());
    }
    state.sync = false;
    for refresh_first in [false, true] {
        if refresh_first {
            state.refresh();
        }
        state.select("one");
        state.select("two");
        if !refresh_first {
            state.refresh();
        }
        let mut jobs = 0;
        // A refresh and the last selected diff must each run once.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while state.busy.is_some() {
            if let Some(done) = state.worker.take() {
                jobs += 1;
                state.finish(done);
            } else {
                assert!(
                    std::time::Instant::now() < deadline,
                    "worker did not finish"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let review = state.review().ok_or("lost review")?;
        assert_eq!(review.name, "two");
        assert_eq!(state.seen(), Some(review.identity.as_str()));
        assert_eq!(jobs, if refresh_first { 2 } else { 3 });
    }
    Ok(())
}

#[test]
#[ignore = "requires LITZE_BIN from mise run desktop-check"]
fn desktop_combines_fields_and_confirms_the_frozen_result() -> Result {
    let tmp = tempfile::tempdir()?;
    let dir = repo(tmp.path(), "app")?;
    fs::write(dir.join("search"), "limit: 0, icon: false\n")?;
    git(&dir, &["commit", "-qam", "settings"])?;
    let session = crate::bridge::prepare(
        Some(&dir),
        &tmp.path().join("team"),
        &["api".into(), "ui".into()],
    )?;
    fs::write(session.join("api/search"), "limit: 2, icon: false\n")?;
    fs::write(session.join("ui/search"), "limit: 3, icon: true\n")?;
    let mut state = State::new(Client::new(session.clone())?);
    state.sync = true;
    state.initialize();
    state.toggle_agent("api");
    state.toggle_agent("ui");
    state.name = TextEdit::new("first");
    state.freeze();
    assert!(state.seen().is_none());
    assert!(!session.join("reviews/first").exists());
    fs::write(session.join("ui/search"), "limit: 0, icon: true\n")?;
    state.refresh();
    state.freeze();
    let review = state.review().ok_or("no review")?;
    assert_eq!(review.combined, ["search"]);
    assert_eq!(state.seen(), Some(review.identity.as_str()));
    assert!(
        state
            .client
            .diff("first", &review.identity)?
            .contains("+limit: 2, icon: true")
    );
    fs::write(session.join("api/search"), "limit: 9, icon: false\n")?;
    state.refresh();
    state.arm(Write::Apply);
    state.confirm();
    assert_eq!(fs::read(dir.join("search"))?, b"limit: 2, icon: true\n");
    assert_eq!(git(&dir, &["diff", "--cached", "--name-only"])?, "");
    Ok(())
}
