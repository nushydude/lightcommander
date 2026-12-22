//! Renaming several items of one folder as a unit.

use crate::model::location::WidePath;
use crate::model::undo::{is_hopeless, problem_lines};
use crate::shell::file_ops::{FileIdentity, UndoRefusal, capture_file_identity, rename_item_safe};
use crate::shell::ops_sta::{
    ChildProblems, ItemOutcome, ItemStatus, StepCheck, WriteRequest, WriteResult,
};
use crate::shell::transfer::{
    TransferControl, TransferPhase, check_item_identity, usable_identity_no_follow,
};
use std::collections::HashSet;

/// Convert validated `(old_name, new_name)` batch pairs into safe sequential rename steps.
/// When any target overlaps another source in the batch (e.g. swap `a->b, b->a` or shift `1->2, 2->3`),
/// routes colliding sources through unique temporary names first so no step fails mid-batch.
#[cfg(test)]
pub fn plan_safe_rename_steps(pairs: &[(String, String)]) -> Vec<(String, String)> {
    plan_safe_rename_steps_indexed(pairs)
        .into_iter()
        .map(|(_, from, to)| (from, to))
        .collect()
}

/// Same as `plan_safe_rename_steps`, tagging each step with its source item index in `pairs`.
pub fn plan_safe_rename_steps_indexed(pairs: &[(String, String)]) -> Vec<(usize, String, String)> {
    let old_set: HashSet<String> = pairs.iter().map(|(o, _)| o.to_lowercase()).collect();
    let needs_hop = pairs.iter().any(|(o, n)| {
        let lo = o.to_lowercase();
        let ln = n.to_lowercase();
        lo != ln && old_set.contains(&ln)
    });
    if !needs_hop {
        return pairs
            .iter()
            .enumerate()
            .map(|(i, (o, n))| (i, o.clone(), n.clone()))
            .collect();
    }

    let mut used: HashSet<String> = old_set;
    for (_, n) in pairs {
        used.insert(n.to_lowercase());
    }

    let mut phase1 = Vec::with_capacity(pairs.len());
    let mut phase2 = Vec::with_capacity(pairs.len());
    for (idx, (old_name, new_name)) in pairs.iter().enumerate() {
        let mut salt = 0u32;
        let tmp = loop {
            let candidate = if salt == 0 {
                format!(".__lc_mr_{idx}_{old_name}")
            } else {
                format!(".__lc_mr_{idx}_{salt}_{old_name}")
            };
            let lower = candidate.to_lowercase();
            if !used.contains(&lower) {
                used.insert(lower);
                break candidate;
            }
            salt += 1;
        };
        phase1.push((idx, old_name.clone(), tmp.clone()));
        phase2.push((idx, tmp, new_name.clone()));
    }
    phase1.extend(phase2);
    phase1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchRenameOutcome {
    Completed {
        count: usize,
        identities: Vec<Option<FileIdentity>>,
    },
    Failed {
        error: String,
        rolled_back: usize,
        /// `(current_name_on_disk, intended_original_name, rollback_error)`
        unresolved: Vec<(String, String, String)>,
    },
}

impl BatchRenameOutcome {
    pub fn format_error(&self) -> Option<String> {
        let BatchRenameOutcome::Failed {
            error,
            rolled_back,
            unresolved,
        } = self
        else {
            return None;
        };
        if unresolved.is_empty() {
            if *rolled_back > 0 {
                Some(format!(
                    "{error}\n\nRolled back {rolled_back} completed rename step(s) to restore original names."
                ))
            } else {
                Some(error.clone())
            }
        } else {
            let mut msg = format!(
                "{error}\n\nSome items could not be automatically restored ({} unresolved):",
                unresolved.len()
            );
            for (cur, orig, rb_err) in unresolved.iter().take(8) {
                msg.push_str(&format!("\n• '{cur}' → '{orig}': {rb_err}"));
            }
            if unresolved.len() > 8 {
                msg.push_str(&format!("\n… and {} more.", unresolved.len() - 8));
            }
            Some(msg)
        }
    }
}

/// Execute a batch rename with `FileIdentity` tracking and automatic reverse-order rollback
/// if any step (including temporary hop steps) fails mid-batch.
#[cfg(test)]
pub fn execute_batch_rename(
    dir: &WidePath,
    pairs: &[(String, String)],
    expected_ids: Option<&[Option<FileIdentity>]>,
) -> BatchRenameOutcome {
    execute_batch_rename_while(dir, pairs, expected_ids, |_| true)
}

/// Execute a batch rename with `FileIdentity` tracking and automatic reverse-order rollback if any
/// step (including temporary hop steps) fails mid-batch. Calls `go_on` with the name of each item
/// before it is renamed. `false` stops there and rolls back, as a failure does.
fn execute_batch_rename_while(
    dir: &WidePath,
    pairs: &[(String, String)],
    expected_ids: Option<&[Option<FileIdentity>]>,
    mut go_on: impl FnMut(&str) -> bool,
) -> BatchRenameOutcome {
    let mut identities: Vec<Option<FileIdentity>> = Vec::with_capacity(pairs.len());
    for (idx, (old_name, _)) in pairs.iter().enumerate() {
        let old_u16: Vec<u16> = old_name.encode_utf16().collect();
        let path = dir.join_child(&old_u16);
        let current_id = capture_file_identity(&path);
        if let Some(exp_slice) = expected_ids
            && let Some(Some(exp)) = exp_slice.get(idx)
            && current_id != Some(*exp)
        {
            return BatchRenameOutcome::Failed {
                error: format!(
                    "Item '{old_name}' changed or was replaced, so nothing was renamed."
                ),
                rolled_back: 0,
                unresolved: Vec::new(),
            };
        }
        identities.push(current_id);
    }

    let mut rolling_back = false;
    run_rename_steps(pairs, identities, |from_n, to_n, expected_id| {
        if !rolling_back && !go_on(from_n) {
            rolling_back = true;
            return Err("The rename was cancelled.".to_string());
        }
        let from_u16: Vec<u16> = from_n.encode_utf16().collect();
        let renamed = rename_item_safe(dir, &from_u16, to_n, expected_id);
        // The first failure ends the batch. Everything after it is the way back.
        rolling_back |= renamed.is_err();
        renamed.map(|path| usable_identity_no_follow(&path))
    })
}

#[cfg(test)]
pub fn execute_batch_rename_with<F>(
    pairs: &[(String, String)],
    identities: &[Option<FileIdentity>],
    mut rename_fn: F,
) -> BatchRenameOutcome
where
    F: FnMut(&str, &str, Option<FileIdentity>) -> Result<(), String>,
{
    run_rename_steps(pairs, identities.to_vec(), |from, to, id| {
        rename_fn(from, to, id).map(|()| None)
    })
}

/// `rename_fn` returns the identity that the item has under its new name, if it can be read. On
/// FAT and exFAT a rename can change it, and the later steps must still know the item. It went to
/// exactly that name on the same volume, so it is the same item.
fn run_rename_steps<F>(
    pairs: &[(String, String)],
    mut identities: Vec<Option<FileIdentity>>,
    mut rename_fn: F,
) -> BatchRenameOutcome
where
    F: FnMut(&str, &str, Option<FileIdentity>) -> Result<Option<FileIdentity>, String>,
{
    let steps = plan_safe_rename_steps_indexed(pairs);
    let mut completed: Vec<(usize, String, String)> = Vec::with_capacity(steps.len());

    for (item_idx, from_n, to_n) in steps {
        let item_id = identities.get(item_idx).copied().flatten();
        match rename_fn(&from_n, &to_n, item_id) {
            Ok(now) => {
                if now.is_some() {
                    identities[item_idx] = now;
                }
                completed.push((item_idx, from_n, to_n));
            }
            Err(err) => {
                let mut rolled_back = 0usize;
                let mut unresolved = Vec::new();
                for (rb_idx, orig_from, moved_to) in completed.into_iter().rev() {
                    let rb_id = identities.get(rb_idx).copied().flatten();
                    match rename_fn(&moved_to, &orig_from, rb_id) {
                        Ok(now) => {
                            if now.is_some() {
                                identities[rb_idx] = now;
                            }
                            rolled_back += 1;
                        }
                        Err(rb_err) => unresolved.push((moved_to, orig_from, rb_err)),
                    }
                }
                return BatchRenameOutcome::Failed {
                    error: err,
                    rolled_back,
                    unresolved,
                };
            }
        }
    }

    BatchRenameOutcome::Completed {
        count: pairs.len(),
        identities,
    }
}

/// Rename each source of the request to the target at the same position, all in one folder. Either
/// every item gets its new name or none does. For Undo and Redo, items that are gone or were
/// replaced are left out first, so that they do not block the others.
pub fn execute_rename(req: &WriteRequest, control: &TransferControl) -> WriteResult {
    let name = |p: &WidePath| String::from_utf16_lossy(p.file_name_u16());
    let dir = req.sources.first().and_then(|s| s.parent());
    let expected = |i: usize| {
        let ids = req.expected_ids.as_ref();
        ids.and_then(|ids| ids.get(i).copied().flatten())
    };
    let mut statuses = vec![ItemStatus::Skipped; req.sources.len()];
    let mut refusal = None;
    let mut left_out = Vec::new();
    let mut batch = Vec::with_capacity(req.sources.len());
    for (i, src) in req.sources.iter().enumerate() {
        if req.check == StepCheck::History
            && let Err(status) = check_item_identity(src, expected(i))
        {
            statuses[i] = status;
            if !is_hopeless(status) {
                let message = problem_lines(&[(src.clone(), status)]).join("\n");
                refusal = Some(UndoRefusal::temporary(message));
                break;
            }
            left_out.push((src.clone(), status));
        } else {
            batch.push(i);
        }
    }
    let mut identities = Vec::new();
    if refusal.is_none()
        && !batch.is_empty()
        && let Some(dir) = &dir
    {
        let pairs: Vec<(String, String)> = batch
            .iter()
            .map(|&i| (name(&req.sources[i]), name(&req.targets[i])))
            .collect();
        let ids: Vec<_> = batch.iter().map(|&i| expected(i)).collect();
        control.update_state(|s| {
            s.phase = TransferPhase::Transferring;
            s.files_total = plan_safe_rename_steps_indexed(&pairs).len() as u64;
        });
        let mut started = 0;
        let mut cancelled = false;
        let outcome = execute_batch_rename_while(dir, &pairs, Some(&ids), |item| {
            cancelled = control.is_cancelled();
            control.update_state(|s| {
                s.files_done = started;
                s.current_item = item.to_string();
            });
            started += 1;
            !cancelled
        });
        let status = match &outcome {
            BatchRenameOutcome::Completed { .. } => ItemStatus::Completed,
            _ if cancelled => ItemStatus::Cancelled,
            _ => ItemStatus::Skipped,
        };
        for &i in &batch {
            statuses[i] = status;
        }
        let is_clean_cancel = matches!(
            &outcome,
            BatchRenameOutcome::Failed { unresolved, .. } if cancelled && unresolved.is_empty()
        );
        if !is_clean_cancel && let Some(mut message) = outcome.format_error() {
            if !left_out.is_empty() {
                let lines = problem_lines(&left_out).join("\n");
                message = format!("{message}\n\nNot renamed:\n{lines}");
            }
            refusal = Some(UndoRefusal::temporary(message));
        }
        if let BatchRenameOutcome::Completed {
            identities: now, ..
        } = outcome
        {
            identities = now;
        }
    }
    control.update_state(|s| s.phase = TransferPhase::Done);
    let is_done = |i: usize| statuses[i] == ItemStatus::Completed;
    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes: std::iter::zip(&req.sources, &req.targets)
            .zip(&statuses)
            .map(|((src, target), status)| ItemOutcome {
                source: src.to_string_lossy(),
                destination: (*status == ItemStatus::Completed).then(|| target.to_string_lossy()),
                status: *status,
            })
            .collect(),
        aborted: statuses.contains(&ItemStatus::Cancelled),
        affected_locations: dir.into_iter().collect(),
        error_message: None,
        completed_pairs: (0..statuses.len())
            .filter(|&i| is_done(i))
            .map(|i| (req.sources[i].clone(), req.targets[i].clone()))
            .collect(),
        identities,
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: ChildProblems::default(),
        refusal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::ops_sta::WriteVerb;

    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(tag: &str, names: &[&str]) -> Self {
            let root = std::env::temp_dir().join(format!(
                "lc-rename-{tag}-{}-{}",
                std::process::id(),
                crate::metrics::qpc_now()
            ));
            std::fs::create_dir_all(&root).unwrap();
            for name in names {
                std::fs::write(root.join(name), name).unwrap();
            }
            Self(root)
        }

        fn path(&self, name: &str) -> WidePath {
            WidePath::from_os_str(self.0.join(name).as_os_str())
        }

        /// Each name in the folder with the content of its file.
        fn files(&self) -> Vec<(String, String)> {
            let mut files: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap())
                .map(|e| {
                    let content = std::fs::read_to_string(e.path()).unwrap();
                    (e.file_name().into_string().unwrap(), content)
                })
                .collect();
            files.sort();
            files
        }

        fn request(&self, pairs: &[(&str, &str)], check: StepCheck) -> WriteRequest {
            let sources: Vec<WidePath> = pairs.iter().map(|(from, _)| self.path(from)).collect();
            WriteRequest {
                operation_id: 1,
                verb: WriteVerb::Rename,
                expected_ids: Some(sources.iter().map(capture_file_identity).collect()),
                sources,
                destination: None,
                rename_on_collision: false,
                owner_hwnd: 0,
                password: None,
                targets: pairs.iter().map(|(_, to)| self.path(to)).collect(),
                check,
            }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn control() -> std::sync::Arc<TransferControl> {
        TransferControl::new(WriteVerb::Rename, String::new(), String::new())
    }

    #[test]
    fn bl080_a_cancelled_rename_puts_every_name_back() {
        let dir = Folder::new("cancel", &["a", "b", "c"]);
        let before = dir.files();
        let id = |n: &str| capture_file_identity(&dir.path(n));
        let ids = [id("a"), id("b"), id("c")];
        // A swap needs temporary names, so there are six steps. Stop before each of them.
        let pairs = [("a", "b"), ("b", "a"), ("c", "d")].map(|(a, b)| (a.into(), b.into()));
        for stop in 0..6 {
            let mut calls = 0;
            let outcome = execute_batch_rename_while(&dir.path(""), &pairs, Some(&ids), |_| {
                calls += 1;
                calls <= stop
            });
            let BatchRenameOutcome::Failed { unresolved, .. } = &outcome else {
                panic!("not stopped at {stop}");
            };
            assert!(unresolved.is_empty(), "{unresolved:?}");
            assert_eq!(calls, stop + 1, "nothing asks again on the way back");
            assert_eq!(dir.files(), before, "stopped at {stop}");
        }

        let ctrl = control();
        ctrl.request_cancel();
        let res = execute_rename(&dir.request(&[("a", "x")], StepCheck::History), &ctrl);
        assert_eq!(res.outcomes[0].status, ItemStatus::Cancelled);
        assert!(res.aborted && res.refusal.is_none() && res.completed_pairs.is_empty());
        assert_eq!(dir.files(), before);
    }

    /// As on FAT and exFAT, where each rename can change the identity.
    #[test]
    fn bl080_a_rename_that_changes_the_identity_of_an_item_can_go_on_and_back() {
        let id = |n: u32| FileIdentity {
            volume_serial: 1,
            index_high: 0,
            index_low: n,
        };
        // A swap needs temporary names, so there are four steps.
        let pairs = [("a", "b"), ("b", "a")].map(|(a, b)| (a.to_string(), b.to_string()));
        let steps = plan_safe_rename_steps_indexed(&pairs).len();
        assert_eq!(steps, 4);
        for (fail_at, is_readable) in (0..=steps).flat_map(|f| [(f, true), (f, false)]) {
            let start = [("a".to_string(), id(1)), ("b".to_string(), id(2))];
            let mut on_disk = std::collections::HashMap::from(start.clone());
            let mut calls = 0;
            let outcome =
                run_rename_steps(&pairs, vec![Some(id(1)), Some(id(2))], |from, to, e| {
                    calls += 1;
                    if calls == fail_at + 1 {
                        return Err("failed".to_string());
                    }
                    let now = on_disk[from];
                    if e != Some(now) {
                        return Err(format!("{from} was replaced"));
                    }
                    on_disk.remove(from);
                    // Without a readable identity, the old one is all there is.
                    let new = if is_readable {
                        id(100 + calls as u32)
                    } else {
                        now
                    };
                    on_disk.insert(to.to_string(), new);
                    Ok(is_readable.then_some(new))
                });
            match outcome {
                BatchRenameOutcome::Completed { identities, .. } => {
                    assert_eq!(fail_at, steps);
                    assert_eq!(identities, ["b", "a"].map(|n| Some(on_disk[n])));
                }
                BatchRenameOutcome::Failed {
                    unresolved,
                    rolled_back,
                    ..
                } => {
                    assert!(unresolved.is_empty(), "at {fail_at}: {unresolved:?}");
                    assert_eq!(rolled_back, fail_at);
                    assert!(on_disk.len() == 2 && on_disk.contains_key("a"));
                }
            }
        }
    }

    #[test]
    fn bl080_a_rename_step_leaves_out_replaced_items_and_never_replaces_a_file() {
        let dir = Folder::new("step", &["a", "b", "c", "taken"]);
        let req = dir.request(&[("a", "a2"), ("b", "b2"), ("c", "c2")], StepCheck::History);
        std::fs::rename(dir.0.join("b"), dir.0.join("kept")).unwrap();
        std::fs::write(dir.0.join("b"), "foreign").unwrap();
        let res = execute_rename(&req, &control());
        assert_eq!(res.summary_counts(), (2, 0, 0, 1, 0));
        assert_eq!(res.completed_pairs.len(), 2);
        assert_eq!(
            res.identities,
            [("a2"), ("c2")].map(|n| capture_file_identity(&dir.path(n)))
        );
        let content = |n: &str| std::fs::read_to_string(dir.0.join(n)).unwrap();
        assert_eq!(content("b"), "foreign");

        // The second name is taken, so the first one is put back.
        let req = dir.request(&[("a2", "a"), ("c2", "taken")], StepCheck::History);
        let before = dir.files();
        let res = execute_rename(&req, &control());
        assert!(res.refusal.as_ref().is_some_and(|r| !r.permanent));
        assert_eq!(res.summary_counts().0, 0);
        assert_eq!(dir.files(), before);
    }
}
