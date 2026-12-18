//! Merging two changes to the same text, by lines, as `git merge-file` does.

use similar::{Algorithm, DiffOp, capture_diff_slices};

/// `ours` and `theirs`, both changed from `base`, as one text; or, where they changed the same
/// lines differently, both of them between conflict marks, as the error.
pub fn merge(base: &str, ours: &str, theirs: &str) -> Result<String, String> {
    let (base, ours, theirs) = (lines(base), lines(ours), lines(theirs));
    let (in_ours, in_theirs) = (matches(&base, &ours), matches(&base, &theirs));
    let mut merged = String::new();
    let mut conflicted = false;
    let (mut b, mut o, mut t) = (0, 0, 0);
    loop {
        let stable = (b..base.len()).find_map(|k| Some((k, in_ours[k]?, in_theirs[k]?)));
        let (kb, ko, kt) = stable.unwrap_or((base.len(), ours.len(), theirs.len()));
        let (cb, co, ct) = (&base[b..kb], &ours[o..ko], &theirs[t..kt]);
        let taken = if co == cb || co == ct {
            ct
        } else if ct == cb {
            co
        } else {
            conflicted = true;
            merged.push_str("<<<<<<< here\n");
            push(&mut merged, co, true);
            merged.push_str("=======\n");
            push(&mut merged, ct, true);
            merged.push_str(">>>>>>> published\n");
            &[]
        };
        push(&mut merged, taken, false);
        if stable.is_none() {
            break;
        }
        push(&mut merged, &base[kb..=kb], false);
        (b, o, t) = (kb + 1, ko + 1, kt + 1);
    }
    if conflicted { Err(merged) } else { Ok(merged) }
}

/// Its lines, each with its line break.
fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Adds `lines`, ending them with a line break if `closed` and they have none.
fn push(text: &mut String, lines: &[&str], closed: bool) {
    lines.iter().for_each(|line| text.push_str(line));
    if closed && !text.ends_with('\n') {
        text.push('\n');
    }
}

/// For each line of `base`, where it is in `changed`, if it's kept there.
fn matches(base: &[&str], changed: &[&str]) -> Vec<Option<usize>> {
    let mut at = vec![None; base.len()];
    for op in capture_diff_slices(Algorithm::Myers, base, changed) {
        if let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = op
        {
            for i in 0..len {
                at[old_index + i] = Some(new_index + i);
            }
        }
    }
    at
}

#[cfg(test)]
mod tests {
    use super::merge;

    #[test]
    fn merges_changes_to_different_lines() {
        let base = "a\nb\nc\nd\n";
        assert_eq!(
            merge(base, "A\nb\nc\nd\n", "a\nb\nc\nD\n"),
            Ok("A\nb\nc\nD\n".into())
        );
        assert_eq!(merge(base, "a\nc\nd\n", "a\nb\nc\nd\ne\n"), Ok("a\nc\nd\ne\n".into()));
    }

    #[test]
    fn marks_changes_to_the_same_lines() {
        let merged = merge("a\nb\nc\n", "a\nx\nc\n", "a\ny\nc\n").unwrap_err();
        assert_eq!(merged, "a\n<<<<<<< here\nx\n=======\ny\n>>>>>>> published\nc\n");
    }
}
