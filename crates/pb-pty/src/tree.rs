//! Finding a program's descendants, so a kill reaches those that left its process group.

use std::collections::HashMap;
use std::process::Command;

use nix::unistd::Pid;

/// A process under the program, with the process group it was in when the table was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Descendant {
    pub(crate) pid: Pid,
    pub(crate) group: Pid,
}

/// Every descendant of `leader` (children, their children, …), from one process-table
/// snapshot. Empty when the table cannot be read.
///
/// A descendant whose parent already exited was reparented to init and is not found: that
/// is the known limit of killing by walking the tree.
pub(crate) fn descendants(leader: Pid) -> Vec<Descendant> {
    // `pid=,ppid=,pgid=` (blank headers) means the same on macOS and procps.
    let Ok(output) = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid="])
        .output()
    else {
        return Vec::new();
    };
    descendants_in(leader, &String::from_utf8_lossy(&output.stdout))
}

/// `descendants` over the text of a `ps` listing; lines that don't parse are skipped.
fn descendants_in(leader: Pid, listing: &str) -> Vec<Descendant> {
    let mut children: HashMap<i32, Vec<Descendant>> = HashMap::new();
    for line in listing.lines() {
        let mut numbers = line.split_whitespace().map(str::parse::<i32>);
        if let (Some(Ok(pid)), Some(Ok(parent)), Some(Ok(group))) =
            (numbers.next(), numbers.next(), numbers.next())
        {
            children.entry(parent).or_default().push(Descendant {
                pid: Pid::from_raw(pid),
                group: Pid::from_raw(group),
            });
        }
    }

    let mut found: Vec<Descendant> = Vec::new();
    let mut queue = vec![leader.as_raw()];
    while let Some(parent) = queue.pop() {
        for child in children.get(&parent).into_iter().flatten() {
            // A pid seen twice would loop forever on a malformed listing.
            if child.pid != leader && !found.iter().any(|seen| seen.pid == child.pid) {
                found.push(*child);
                queue.push(child.pid.as_raw());
            }
        }
    }
    found
}

/// The pids in `tree` that are no longer in `group`: those a signal to the group misses.
pub(crate) fn outside_group(tree: &[Descendant], group: Pid) -> Vec<Pid> {
    tree.iter()
        .filter(|child| child.group != group)
        .map(|child| child.pid)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_listing_gives_the_whole_subtree_and_skips_bad_lines() {
        let listing =
            "  10 1 10\n 11 10 10\n  12 11 12\n  13 1 13\nnot a line\n 14 12 12\n 15 10\n";

        let mut found: Vec<(i32, i32)> = descendants_in(Pid::from_raw(10), listing)
            .into_iter()
            .map(|d| (d.pid.as_raw(), d.group.as_raw()))
            .collect();
        found.sort_unstable();

        assert_eq!(found, vec![(11, 10), (12, 12), (14, 12)]);
    }

    #[test]
    fn only_descendants_that_left_the_group_are_outside_it() {
        let tree = descendants_in(Pid::from_raw(10), " 11 10 10\n 12 11 12\n 14 12 12\n");

        let outside = outside_group(&tree, Pid::from_raw(10));

        assert_eq!(outside.len(), 2);
        assert!(!outside.contains(&Pid::from_raw(11)), "{outside:?}");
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
        for child in &found {
            let _ = nix::sys::signal::kill(child.pid, nix::sys::signal::Signal::SIGKILL);
        }
        let group = nix::unistd::getpgid(Some(leader)).unwrap();
        let _ = root.kill();
        let _ = root.wait();

        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().all(|child| child.group == group), "{found:?}");
    }
}
