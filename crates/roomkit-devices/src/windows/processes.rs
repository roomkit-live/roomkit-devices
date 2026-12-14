//! WASAPI includes descendants. Do not sum overlapping trees twice or open
//! a tree containing our own process or an explicitly excluded application.
use std::collections::{HashMap, HashSet};

use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::core::Owned;

use crate::desktop::{Selection, Source};
use crate::{CaptureTarget, Result};

pub(super) struct Processes(HashMap<u32, (u32, String)>);

impl Processes {
    pub(super) fn snapshot() -> Result<Self> {
        let mut entries = HashMap::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: we own the snapshot handle and pass a sized, writable entry.
        unsafe {
            let snapshot = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
            Process32FirstW(*snapshot, &mut entry)?;
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                entries.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
                if Process32NextW(*snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        Ok(Self(entries))
    }

    pub(super) fn name(&self, pid: u32) -> Option<String> {
        self.0.get(&pid).map(|(_, name)| name.clone())
    }

    fn ancestors(&self, pid: u32) -> impl Iterator<Item = u32> + '_ {
        std::iter::successors(Some(pid), |p| self.0.get(p).map(|(parent, _)| *parent))
            .skip(1)
            .take_while(|p| *p != 0)
            .take(self.0.len())
    }

    pub(super) fn prune_trees(&self, target: &CaptureTarget, selection: &mut Selection) {
        let mut blocked: HashSet<_> = self.ancestors(std::process::id()).collect();
        if let CaptureTarget::System {
            exclude_bundle_ids,
            exclude_pids,
        } = target
        {
            for (&pid, (_, name)) in &self.0 {
                if exclude_pids.contains(&(pid as i32))
                    || exclude_bundle_ids
                        .iter()
                        .any(|id| name.eq_ignore_ascii_case(id))
                {
                    blocked.extend(self.ancestors(pid));
                }
            }
        }
        if matches!(target, CaptureTarget::Apps { .. }) {
            selection
                .matched
                .retain(|pid| !blocked.contains(&(*pid as u32)));
        }
        let mut roots = HashSet::new();
        selection.sources.retain(|s| match s {
            Source::Output(pid) => !blocked.contains(pid) && roots.insert(*pid),
            _ => false,
        });
        selection.sources.retain(|s| matches!(s, Source::Output(pid) if !self.ancestors(*pid).any(|p| roots.contains(&p))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn processes() -> Processes {
        Processes(HashMap::from([
            (11, (0, "browser.exe".into())),
            (12, (11, "renderer.exe".into())),
            (13, (12, "audio.exe".into())),
            (14, (11, "other.exe".into())),
        ]))
    }

    #[test]
    fn overlapping_application_trees_are_captured_once() {
        let mut selection = Selection {
            sources: [13, 11, 12, 11].map(Source::Output).to_vec(),
            matched: vec![11, 12, 13],
        };
        let apps = CaptureTarget::Apps {
            pids: selection.matched.clone(),
            bundle_ids: vec![],
        };
        processes().prune_trees(&apps, &mut selection);
        assert_eq!(selection.sources, [Source::Output(11)]);
    }

    #[test]
    fn an_excluded_descendant_disqualifies_its_ancestors_but_not_its_siblings() {
        let mut selection = Selection {
            sources: [11, 12, 14].map(Source::Output).to_vec(),
            matched: vec![13],
        };
        let system = CaptureTarget::System {
            exclude_bundle_ids: vec!["Audio.EXE".into()],
            exclude_pids: vec![],
        };
        processes().prune_trees(&system, &mut selection);
        assert_eq!(selection.sources, [Source::Output(14)]);
    }
}
