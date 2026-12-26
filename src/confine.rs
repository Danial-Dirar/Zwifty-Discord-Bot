//! Confines the radio player to the gate, by the operating system's own rules.
//!
//! ffmpeg is told to fetch through the gate (`crate::gate`). But what it fetches can ask it for
//! more: a playlist may name an address in a form that makes ffmpeg connect by itself
//! (`httpproxy://…`), and ffmpeg's own list of allowed protocols cannot forbid that form,
//! because https needs it to reach the gate. So the player runs under a rule of the system
//! itself: the only network connection it can make is the one to the gate.
//!
//! - **macOS**: `sandbox-exec`, with a profile that denies all use of the network except TCP to
//!   the gate's port on this computer.
//! - **Linux**: Landlock (kernel 6.7 or later). It allows TCP connections to the gate's port
//!   and to no other. Landlock knows ports, not hosts: the same port on another computer could
//!   still be connected to. The gate's port is picked by the system at each start and is known
//!   to nobody outside.
//! - **Other systems** have no such rule here, and radio streams are not played on them.

use std::{io, net::SocketAddr, process::Command};

/// `None` when this computer can confine the player. Otherwise the reason, in plain words, for
/// the log at startup.
pub fn problem() -> Option<String> {
    system::problem()
}

/// A command that runs `program` able to connect to `gate` and to nothing else. The caller adds
/// the arguments.
pub fn command(program: &str, gate: SocketAddr) -> io::Result<Command> {
    system::command(program, gate)
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;

    const SANDBOX: &str = "/usr/bin/sandbox-exec";

    pub fn problem() -> Option<String> {
        (!std::path::Path::new(SANDBOX).exists()).then(|| format!("{SANDBOX} is missing, so the radio player cannot be confined"))
    }

    pub fn command(program: &str, gate: SocketAddr) -> io::Result<Command> {
        // Later rules win: everything about the network is denied, then the one way out is
        // allowed. All else (reading its libraries, writing sound to its pipe) stays as it is.
        let profile =
            format!("(version 1)(allow default)(deny network*)(allow network-outbound (remote tcp \"localhost:{}\"))", gate.port());
        let mut command = Command::new(SANDBOX);
        command.args(["-p", &profile]).arg(program);
        Ok(command)
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::os::unix::process::CommandExt as _;

    use landlock::{
        AccessNet, CompatLevel, Compatible as _, NetPort, Ruleset, RulesetAttr as _, RulesetCreated, RulesetCreatedAttr as _,
        RulesetError, RulesetStatus,
    };

    use super::*;

    /// TCP connections and listening are ruled; connecting to `port` is the one thing allowed.
    /// A kernel that cannot keep this rule gives an error, not a weaker rule.
    fn rules(port: u16) -> Result<RulesetCreated, RulesetError> {
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)?
            .create()?
            .add_rule(NetPort::new(port, AccessNet::ConnectTcp))
    }

    pub fn problem() -> Option<String> {
        rules(1).err().map(|error| format!("this Linux kernel cannot confine the radio player (Landlock network rules need Linux 6.7 or later): {error}"))
    }

    pub fn command(program: &str, gate: SocketAddr) -> io::Result<Command> {
        // Built here, before the new process exists: only the last step is left for it.
        let mut rules = Some(rules(gate.port()).map_err(io::Error::other)?);
        let mut command = Command::new(program);
        let confine = move || {
            let refused = || io::Error::from(io::ErrorKind::PermissionDenied);
            let status = rules.take().ok_or_else(refused)?.restrict_self().map_err(|_| refused())?;
            // Without the rule in force the player is not started at all.
            if status.ruleset == RulesetStatus::FullyEnforced { Ok(()) } else { Err(refused()) }
        };
        // SAFETY: the closure runs in the new process, between fork and exec, where only
        // async-signal-safe work is allowed. It makes two system calls (prctl for no_new_privs
        // and landlock_restrict_self) on a ruleset that already exists. It takes no lock and
        // allocates no memory.
        unsafe { command.pre_exec(confine) };
        Ok(command)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod system {
    use super::*;

    const WHY: &str = "this system has no way here to confine the radio player, so radio streams are not played on it";

    pub fn problem() -> Option<String> {
        Some(WHY.to_owned())
    }

    pub fn command(_program: &str, _gate: SocketAddr) -> io::Result<Command> {
        Err(io::Error::other(WHY))
    }
}
