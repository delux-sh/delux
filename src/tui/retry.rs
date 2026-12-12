use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::{Command, Picker};
use crate::app::{Inventory, Status};
use crate::state::{StateChange, WorkspaceHost};
use crate::workers::Worker;

#[derive(Default)]
pub(super) struct ProbePolicy {
    refresh_visible: Option<HashMap<String, Option<String>>>,
    requested: Vec<Worker>,
    failures: HashMap<String, Retry>,
}

struct Retry {
    host: WorkspaceHost,
    failures: u8,
    due: Option<Instant>,
}

impl Picker {
    pub(super) fn computer_hidden(&self, worker: &Worker) -> bool {
        self.state
            .computers
            .hidden
            .iter()
            .any(|host| host.matches(worker))
    }

    pub(super) fn computer_used(&self, worker: &Worker) -> bool {
        worker.destination.is_none()
            || self
                .state
                .computers
                .used
                .iter()
                .any(|host| host.matches(worker))
    }

    pub(super) fn mark_computer_used(&mut self, worker: &Worker) {
        if !self.computer_used(worker) {
            self.persist_state(StateChange::UseComputer(&WorkspaceHost::from_worker(
                worker,
            )));
        }
    }

    pub(super) fn refresh_computers(&mut self) -> Command {
        self.probe_policy.refresh_visible = Some(
            self.rows
                .iter()
                .filter_map(|row| self.row_entry(*row))
                .map(|entry| (entry.worker.key.clone(), entry.worker.destination.clone()))
                .collect(),
        );
        self.rescan(true)
    }

    pub(super) fn refresh_restored_computer(&mut self, worker: &Worker) -> Command {
        self.probe_policy.refresh_visible = Some(HashMap::new());
        self.probe_policy.requested.push(worker.clone());
        self.rescan(false)
    }

    pub(super) fn forget_discovery_requests(&mut self) {
        self.probe_policy.refresh_visible = None;
        self.probe_policy.requested.clear();
    }

    pub(super) fn prepare_discovery_probes(&mut self, workers: &mut Vec<Worker>) {
        let visible = self.probe_policy.refresh_visible.take();
        let requested = std::mem::take(&mut self.probe_policy.requested);
        self.probe_policy
            .failures
            .retain(|_, retry| workers.iter().any(|worker| retry.host.matches(worker)));
        workers.retain(|worker| {
            if self.computer_hidden(worker) {
                return false;
            }
            if requested.iter().any(|request| {
                request.key == worker.key && request.destination == worker.destination
            }) {
                return true;
            }
            if let Some(destinations) = &visible {
                return destinations.get(&worker.key) == Some(&worker.destination);
            }
            let status = self
                .entries
                .iter()
                .find(|entry| {
                    entry.worker.key == worker.key && entry.worker.destination == worker.destination
                })
                .map_or(Status::NotChecked, |entry| entry.status());
            if self.computer_used(worker) {
                matches!(
                    status,
                    Status::Ready | Status::NotChecked | Status::Scanning
                )
            } else {
                false
            }
        });
        self.pending = workers.iter().map(|worker| worker.key.clone()).collect();
        for entry in &mut self.entries {
            if self.pending.contains(&entry.worker.key) {
                if entry.status() == Status::NotChecked {
                    entry.inventory = None;
                }
            } else if entry.inventory.is_none() {
                entry.inventory = Some(Inventory {
                    worker: entry.worker.clone(),
                    sessions: Vec::new(),
                    status: Status::NotChecked,
                    detail: "Check interrupted. Open this computer to check it.".into(),
                });
            }
        }
    }

    pub(super) fn retry_computers(&mut self, workers: Vec<Worker>) -> Option<Command> {
        for worker in workers {
            if self.can_probe(&worker)
                && !self.pending.contains(&worker.key)
                && !self.probe_policy.requested.iter().any(|queued| {
                    queued.key == worker.key && queued.destination == worker.destination
                })
            {
                self.probe_policy.requested.push(worker);
            }
        }
        self.probe_tick(self.clock.unwrap_or_else(Instant::now))
    }

    pub(super) fn record_probe_result(&mut self, inventory: &Inventory) {
        let worker = &inventory.worker;
        if !self.computer_used(worker) || self.computer_hidden(worker) || !transient(inventory) {
            self.probe_policy.failures.remove(&worker.key);
            return;
        }
        let now = self.clock.unwrap_or_else(Instant::now);
        let retry = self
            .probe_policy
            .failures
            .entry(worker.key.clone())
            .or_insert_with(|| Retry {
                host: WorkspaceHost::from_worker(worker),
                failures: 0,
                due: None,
            });
        if !retry.host.matches(worker) {
            retry.host = WorkspaceHost::from_worker(worker);
            retry.failures = 0;
        }
        let seconds = match retry.failures {
            0 => 5,
            1 => 30,
            _ => 120,
        };
        retry.failures = retry.failures.saturating_add(1);
        retry.due = Some(now + Duration::from_secs(seconds));
    }

    pub(super) fn probe_tick(&mut self, now: Instant) -> Option<Command> {
        if self.quit
            || self.scanning
            || self.creation_pending.is_some()
            || self.ending_pending.is_some()
            || self.renaming_pending.is_some()
        {
            return None;
        }
        let mut workers = std::mem::take(&mut self.probe_policy.requested);
        workers.retain(|worker| self.can_probe(worker));
        for entry in &self.entries {
            let worker = &entry.worker;
            if self.can_probe(worker)
                && self.computer_used(worker)
                && self
                    .probe_policy
                    .failures
                    .get(&worker.key)
                    .is_some_and(|retry| {
                        retry.host.matches(worker) && retry.due.is_some_and(|due| now >= due)
                    })
                && !workers.iter().any(|queued| queued.key == worker.key)
                && !self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.matches(worker, None))
                && !self
                    .input
                    .as_ref()
                    .is_some_and(|input| input.key == worker.key)
            {
                workers.push(worker.clone());
            }
        }
        if workers.is_empty() {
            return None;
        }
        let cancel = self.cancel.child();
        self.scan_cancel = Some(cancel.clone());
        self.scanning = true;
        self.reorder_on_scan = false;
        self.pending = workers.iter().map(|worker| worker.key.clone()).collect();
        for entry in &mut self.entries {
            if self.pending.contains(&entry.worker.key) && entry.status() == Status::NotChecked {
                entry.inventory = None;
            }
        }
        Some(Command::Scan {
            generation: self.generation,
            cancel,
            workers,
        })
    }

    pub(super) fn forget_computer_requests(&mut self, worker: &Worker) {
        self.probe_policy.failures.remove(&worker.key);
        self.probe_policy
            .requested
            .retain(|queued| queued.key != worker.key);
        self.workspace_ui.cancel_checks_for(worker);
        if self.pending.contains(&worker.key) {
            // Inventory shares one cancellation scope; discovery does not contact
            // computers and will apply the hidden preference when it completes.
            for entry in &self.entries {
                if entry.worker.key != worker.key
                    && self.pending.contains(&entry.worker.key)
                    && !self.computer_hidden(&entry.worker)
                {
                    self.probe_policy.requested.push(entry.worker.clone());
                }
            }
            if let Some(cancel) = self.scan_cancel.take() {
                cancel.cancel();
            }
            self.generation += 1;
            self.scanning = false;
            self.pending.clear();
        }
        if let Some((_, cancel)) = self.preview_inflight.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.status_cancel.take() {
            cancel.cancel();
        }
        self.status_inflight = None;
        self.status_pending.clear();
        self.preview_target = None;
        self.previews.retain(|(key, _), _| *key != worker.key);
        self.continuity
            .probe_targets
            .retain(|host| !host.matches(worker));
    }
}

fn transient(inventory: &Inventory) -> bool {
    if !matches!(inventory.status, Status::Unreachable | Status::ProbeFailed) {
        return false;
    }
    let detail = inventory.detail.to_ascii_lowercase();
    detail.contains("connection reset") || detail.contains("timed out")
}
