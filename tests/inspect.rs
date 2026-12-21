//! Text comparisons follow file identity through a rename and composition.

use litze::{Snapshot, TextDiff, compose};

#[test]
fn edits_follow_renames_in_either_order() -> Result<(), Box<dyn std::error::Error>> {
    let base = Snapshot::new([("search", "page=10"), ("other", "")]);
    let mut layout = base.fork("layout");
    layout.rename("search", "results")?;
    let layout = layout.change();
    let moved = layout.text_diff("results").ok_or("missing moved file")?;
    assert!(moved.edits.is_empty(), "a pure rename changed the text");
    assert!(layout.text_diff("search").is_none());
    let mut api = base.fork("api");
    api.write("search", "page=20");
    let api = api.change();
    let changed = api.text_diff("search").ok_or("missing edit")?;
    assert_eq!(changed.edits.len(), 1);
    assert_eq!(changed.edits.first().map(|e| e.old.clone()), Some(5..6));
    let forward = compose(&base, &[layout.clone(), api.clone()])?;
    let reversed = compose(&base, &[api.clone(), layout])?;
    assert_eq!(forward.id(), reversed.id());
    for candidate in [forward, reversed] {
        assert_eq!(candidate.text_diff("results").as_ref(), Some(&changed));
        assert!(candidate.text_diff("search").is_none());
        assert!(candidate.text_diff("other").is_none());
    }
    Ok(())
}

#[test]
fn new_file_at_old_path_is_a_separate_addition() -> Result<(), Box<dyn std::error::Error>> {
    let base = Snapshot::new([("a", "foo"), ("b", "bar")]);
    let mut w = base.fork("agent");
    w.rename("a", "new")?;
    w.write("new", "fox");
    w.write("a", "fob");
    w.delete("b")?;
    w.write("bin", [0xff]);
    let change = w.change();
    let candidate = compose(&base, std::slice::from_ref(&change))?;
    for (path, old, new) in [("new", "foo", "fox"), ("a", "", "fob"), ("b", "bar", "")] {
        let expected = TextDiff::between(old.as_bytes(), new.as_bytes());
        assert_eq!(change.text_diff(path), expected);
        assert_eq!(candidate.text_diff(path), expected);
    }
    assert!(candidate.text_diff("bin").is_none());
    assert!(change.text_diff("bin").is_none());
    Ok(())
}
