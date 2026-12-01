use aw_runner::{checkpoint, process, session};

fn main() {
    let action = std::env::args().nth(1).unwrap_or_else(|| "kill".to_owned());
    let report = match action.as_str() {
        "launch" => process::control(process::ProcessAction::Launch),
        "pause" => process::control(process::ProcessAction::Pause),
        "resume" => process::control(process::ProcessAction::Resume),
        "stop" => process::control(process::ProcessAction::Stop),
        _ => process::control(process::ProcessAction::Kill),
    };
    if report != process::ProcessReport::Unsupported {
        eprintln!("runner control did not fail closed");
        std::process::exit(1);
    }
    println!("unsupported");
    println!("reconnect {}", session::reconnect());
    println!("capture {}", checkpoint::capture());
    std::process::exit(2);
}
