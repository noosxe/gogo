//! `--check-skin` (design 25 §8, design 27 §8): load a skin folder and print what the
//! loader found.

use std::path::Path;

use gogo_skin::{Finding, Report, SkinPackage};

/// Where, the code and the message.
fn line(f: &Finding) -> String {
    format!("{}: {} ({})", f.location, f.message, f.code)
}

/// One line per error.
pub(crate) fn error_lines(report: &Report) -> Vec<String> {
    report.errors().map(line).collect()
}

/// One line per warning, saying that it is one.
pub(crate) fn warning_lines(report: &Report) -> Vec<String> {
    report
        .warnings()
        .map(|f| format!("warning: {}", line(f)))
        .collect()
}

fn print(finding: &Finding) {
    eprintln!("{:?}", miette::Report::new(finding.clone()));
}

/// Prints the findings to stderr and a summary to stdout. `true` when there are no errors;
/// warnings alone fail nothing.
pub(crate) fn run(dir: &Path) -> bool {
    let (report, loaded, problems) = match SkinPackage::load(dir) {
        Ok(package) => {
            let mut problems = package.popup_problems();
            problems.extend(package.toggle_problems());
            (package.report().clone(), true, problems)
        }
        Err(report) => (report, false, Vec::new()),
    };
    for problem in &problems {
        eprintln!("warning: {problem}");
    }
    for finding in report.findings() {
        print(finding);
    }
    if report.suppressed() > 0 {
        eprintln!("{} more findings are not shown", report.suppressed());
    }
    let ok = loaded && report.error_total() == 0;
    println!(
        "{}: {} errors, {} warnings{}",
        dir.display(),
        report.error_total(),
        report.warning_total() + problems.len(),
        if loaded {
            ""
        } else {
            "; the skin does not load"
        }
    );
    ok
}
