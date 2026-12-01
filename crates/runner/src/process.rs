//! Process actions. This module does not spawn, signal, or kill an OS process.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessAction {
    Launch,
    Pause,
    Resume,
    Stop,
    Kill,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessReport {
    /// No verified process binding or harness capability exists.
    Unsupported,
}

impl ProcessAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Stop => "stop",
            Self::Kill => "kill",
        }
    }
}

/// Report the action as unsupported. This does not signal or create a process.
pub fn control(action: ProcessAction) -> ProcessReport {
    match action {
        ProcessAction::Launch
        | ProcessAction::Pause
        | ProcessAction::Resume
        | ProcessAction::Stop
        | ProcessAction::Kill => ProcessReport::Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_actions_are_unsupported() {
        for action in [
            ProcessAction::Launch,
            ProcessAction::Pause,
            ProcessAction::Resume,
            ProcessAction::Stop,
            ProcessAction::Kill,
        ] {
            assert_eq!(control(action), ProcessReport::Unsupported);
        }
    }
}
