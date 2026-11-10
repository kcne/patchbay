//! Finding a program's descendants, so a kill reaches those that left its process group.

use std::collections::HashMap;
use std::process::Command;

use nix::unistd::Pid;

/// Every descendant of `leader` (children, their children, …), from one process-table
/// snapshot. Empty when the table cannot be read.
///
/// A descendant whose parent already exited was reparented to init and is not found: that
/// is the known limit of killing by walking the tree.
pub(crate) fn descendants(leader: Pid) -> Vec<Pid> {
    // `pid=,ppid=` (blank headers) means the same on macOS and procps.
    let Ok(output) = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output() else {
        return Vec::new();
    };
    descendants_in(leader, &String::from_utf8_lossy(&output.stdout))
}

/// `descendants` over the text of a `ps` listing; lines that don't parse are skipped.
fn descendants_in(leader: Pid, listing: &str) -> Vec<Pid> {
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for line in listing.lines() {
        let mut numbers = line.split_whitespace().map(str::parse::<i32>);
        if let (Some(Ok(pid)), Some(Ok(parent))) = (numbers.next(), numbers.next()) {
            children.entry(parent).or_default().push(pid);
        }
    }

    let mut found = Vec::new();
    let mut queue = vec![leader.as_raw()];
    while let Some(parent) = queue.pop() {
        for &child in children.get(&parent).into_iter().flatten() {
            // A pid seen twice would loop forever on a malformed listing.
            if child != leader.as_raw() && !found.contains(&Pid::from_raw(child)) {
                found.push(Pid::from_raw(child));
                queue.push(child);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_listing_gives_the_whole_subtree_and_skips_bad_lines() {
        let listing = "  10 1\n 11 10\n  12 11\n  13 1\nnot a line\n 14 12\n";

        let mut found: Vec<i32> = descendants_in(Pid::from_raw(10), listing)
            .into_iter()
            .map(Pid::as_raw)
            .collect();
        found.sort_unstable();

        assert_eq!(found, vec![11, 12, 14]);
    }

    #[test]
    fn a_spawned_shell_tree_is_found_from_its_root() {
        let mut root = Command::new("sh")
            .args(["-c", "sleep 60 & sleep 60 & wait"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let leader = Pid::from_raw(i32::try_from(root.id()).unwrap());

        // The shell forks its children a moment after it starts.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found = descendants(leader);
        while found.len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            found = descendants(leader);
        }
        for pid in &found {
            let _ = nix::sys::signal::kill(*pid, nix::sys::signal::Signal::SIGKILL);
        }
        let _ = root.kill();
        let _ = root.wait();

        assert_eq!(found.len(), 2, "{found:?}");
    }
}
