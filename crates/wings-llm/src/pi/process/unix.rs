use std::collections::HashMap;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

pub(super) fn terminate(group: i32) {
    // Pi's Bash tool creates a new group. Walk the still-owned tree before
    // killing Pi, since the kernel reparents those descendants after exit.
    if signal(group, libc::SIGSTOP) {
        terminate_descendants(group as u32);
    }
    signal(-group, libc::SIGKILL);
}

fn terminate_descendants(root: u32) {
    let Ok(mut system) = System::new() else {
        return;
    };
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, process) in system.processes() {
        if let Some(parent) = process.parent() {
            children.entry(parent).or_default().push(*pid);
        }
    }
    let mut tree = vec![Pid::from_u32(root)];
    let mut offset = 0;
    while let Some(pid) = tree.get(offset) {
        if let Some(nested) = children.remove(pid) {
            tree.extend(nested);
        }
        offset += 1;
    }
    for pid in tree.into_iter().skip(1).rev() {
        let pid = pid.as_u32() as i32;
        // A detached leader's group may still contain a child spawned after
        // enumeration. Only signal groups whose leader is in the owned tree.
        if unsafe { libc::getpgid(pid) } == pid {
            signal(-pid, libc::SIGKILL);
        }
        signal(pid, libc::SIGKILL);
    }
}

fn signal(pid: i32, signal: i32) -> bool {
    unsafe { libc::kill(pid, signal) == 0 }
}
