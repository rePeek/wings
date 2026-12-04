use std::io;
use tokio::process::{Child, Command};

mod unix;

pub(crate) struct Tree {
    group: i32,
}

impl Tree {
    pub(crate) fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
        use std::os::unix::process::CommandExt as _;
        command.as_std_mut().process_group(0);
        let child = command.spawn()?;
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .ok_or_else(|| io::Error::other("Pi did not provide a process group"))?;
        Ok((child, Self { group }))
    }

    pub(crate) async fn terminate(&self, child: Option<u32>) {
        let group = self.group;
        if child == Some(group as u32) {
            let _ = tokio::task::spawn_blocking(move || unix::terminate(group)).await;
        }
    }
}
