use std::io::{self, Write};

use owo_colors::OwoColorize;

use bestool_alertd::check::{CheckOutcome, CheckStatus, OverallResult};

use super::{SweepSource, order};

/// Render the full human-readable output: grouped check list, blank line,
/// result line, and dimmed source note. `results` is the complete, sorted set;
/// the displayed list hides passing and skipped checks unless `show_all` is set
/// (so a clean sweep shows nothing), but the result line always counts the full
/// set regardless of what is displayed.
pub fn render_plain<W: Write>(
	out: &mut W,
	results: &[CheckOutcome],
	show_all: bool,
	overall: OverallResult,
	source: &SweepSource,
	use_colours: bool,
) -> io::Result<()> {
	// Each row's label is formatted once here and reused for the width pass and
	// the line itself.
	let displayed: Vec<(&CheckOutcome, String)> = results
		.iter()
		.filter(|o| order::keep_in_replay(&o.check.status, show_all))
		.map(|o| (o, o.row_id()))
		.collect();
	let width = displayed
		.iter()
		.map(|(_, name)| name.len())
		.max()
		.unwrap_or(0);
	for (outcome, name) in &displayed {
		write_check_line(out, outcome, name, width, use_colours)?;
	}
	if !displayed.is_empty() {
		writeln!(out)?;
	}
	write_result_line(out, results, overall, use_colours)?;
	write_source_note(out, source, use_colours)?;
	Ok(())
}

pub fn write_check_line<W: Write>(
	out: &mut W,
	outcome: &CheckOutcome,
	name: &str,
	name_width: usize,
	use_colours: bool,
) -> io::Result<()> {
	let check = &outcome.check;
	let tag = match &check.status {
		CheckStatus::Pass => colour_pass(use_colours, "PASS"),
		CheckStatus::Skip(_) => colour_skip(use_colours, "SKIP"),
		CheckStatus::Warning(_) => colour_warn(use_colours, "WARN"),
		CheckStatus::Fail(_) => colour_fail(use_colours, "FAIL"),
		CheckStatus::Broken(_) => colour_broken(use_colours, "BRKN"),
	};
	writeln!(
		out,
		"  {tag}    {name:<width$}   {summary}",
		name = name,
		width = name_width,
		summary = check.summary,
	)?;
	if let Some(r) = check.status.reason()
		&& !r.is_empty()
	{
		let dim = if use_colours {
			format!("{}", r.dimmed())
		} else {
			r.to_string()
		};
		writeln!(
			out,
			"          {empty:<width$}     {dim}",
			empty = "",
			width = name_width,
		)?;
	}
	Ok(())
}

pub fn write_result_line<W: Write>(
	out: &mut W,
	results: &[CheckOutcome],
	overall: OverallResult,
	use_colours: bool,
) -> io::Result<()> {
	let (mut passes, mut warnings, mut fails, mut skips, mut brokens) =
		(0usize, 0usize, 0usize, 0usize, 0usize);
	for CheckOutcome { check, .. } in results {
		match &check.status {
			CheckStatus::Pass => passes += 1,
			CheckStatus::Skip(_) => skips += 1,
			CheckStatus::Warning(_) => warnings += 1,
			CheckStatus::Fail(_) => fails += 1,
			CheckStatus::Broken(_) => brokens += 1,
		}
	}
	let label = overall.label();
	let label_coloured = match overall {
		OverallResult::Healthy => colour_pass(use_colours, label),
		OverallResult::Degraded => colour_warn(use_colours, label),
		OverallResult::Failing => colour_fail(use_colours, label),
	};
	writeln!(
		out,
		"Result: {label_coloured} ({passes} passed, {fails} failed, {warnings} warning{plural}, {brokens} broken, {skips} skipped)",
		plural = if warnings == 1 { "" } else { "s" },
	)
}

pub fn write_source_note<W: Write>(
	out: &mut W,
	source: &SweepSource,
	use_colours: bool,
) -> io::Result<()> {
	let line = match source {
		SweepSource::Local => "Source: computed locally on this host".to_string(),
		SweepSource::DaemonStreamed => "Source: alertd daemon (just now, on demand)".to_string(),
		SweepSource::DaemonCached { computed_at } => {
			let age = humanise_age_since(*computed_at);
			format!("Source: alertd daemon (computed {age} ago, at {computed_at})")
		}
	};
	if use_colours {
		writeln!(out, "{}", line.dimmed())
	} else {
		writeln!(out, "{line}")
	}
}

pub fn humanise_age_since(then: jiff::Timestamp) -> String {
	let now = jiff::Timestamp::now();
	let secs = now.as_second().saturating_sub(then.as_second()).max(0) as u64;
	if secs < 60 {
		format!("{secs}s")
	} else if secs < 3600 {
		format!("{}m {}s", secs / 60, secs % 60)
	} else {
		format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
	}
}

fn colour_pass(use_colours: bool, s: &str) -> String {
	if use_colours {
		format!("{}", s.green().bold())
	} else {
		s.to_string()
	}
}

fn colour_skip(use_colours: bool, s: &str) -> String {
	if use_colours {
		format!("{}", s.dimmed().bold())
	} else {
		s.to_string()
	}
}

fn colour_warn(use_colours: bool, s: &str) -> String {
	if use_colours {
		format!("{}", s.yellow().bold())
	} else {
		s.to_string()
	}
}

fn colour_fail(use_colours: bool, s: &str) -> String {
	if use_colours {
		format!("{}", s.red().bold())
	} else {
		s.to_string()
	}
}

fn colour_broken(use_colours: bool, s: &str) -> String {
	if use_colours {
		format!("{}", s.magenta().bold())
	} else {
		s.to_string()
	}
}

#[cfg(test)]
mod tests {
	use bestool_alertd::{check::Check, subject::Subject};

	use super::*;
	use crate::actions::tamanu::doctor::order::filter_and_sort;

	fn on(check: Check) -> CheckOutcome {
		CheckOutcome {
			subject: Subject::Machine,
			check,
			on_wire: true,
		}
	}
	fn pass(name: &'static str) -> CheckOutcome {
		on(Check::pass(name, "ok"))
	}
	fn warn(name: &'static str) -> CheckOutcome {
		on(Check::warning(name, "deg", "reason"))
	}
	fn fail(name: &'static str) -> CheckOutcome {
		on(Check::fail(name, "bad", "reason"))
	}
	fn skip(name: &'static str) -> CheckOutcome {
		on(Check::skip(name, "not run", "reason"))
	}
	fn broken(name: &'static str) -> CheckOutcome {
		on(Check::broken(name, "broke", "reason"))
	}

	#[test]
	fn render_plain_lists_results_in_severity_order() {
		let raw = vec![fail("z-fail"), pass("a-pass"), warn("m-warn")];
		let sorted = filter_and_sort(&raw, true);
		let overall =
			OverallResult::from_checks(&sorted.iter().map(|o| o.check.clone()).collect::<Vec<_>>());
		let mut buf = Vec::new();
		render_plain(&mut buf, &sorted, true, overall, &SweepSource::Local, false).unwrap();
		let out = String::from_utf8(buf).unwrap();
		let pass_pos = out.find("a-pass").unwrap();
		let warn_pos = out.find("m-warn").unwrap();
		let fail_pos = out.find("z-fail").unwrap();
		assert!(pass_pos < warn_pos);
		assert!(warn_pos < fail_pos);
		assert!(out.contains("FAILING"));
		assert!(out.contains("1 failed"));
	}

	#[test]
	fn render_plain_default_shows_just_result_line_when_clean() {
		let raw = vec![pass("a"), pass("b"), skip("c")];
		let sorted = filter_and_sort(&raw, true);
		let overall =
			OverallResult::from_checks(&raw.iter().map(|o| o.check.clone()).collect::<Vec<_>>());
		let mut buf = Vec::new();
		render_plain(
			&mut buf,
			&sorted,
			false,
			overall,
			&SweepSource::Local,
			false,
		)
		.unwrap();
		let out = String::from_utf8(buf).unwrap();
		assert!(!out.contains("PASS"));
		assert!(!out.contains("SKIP"));
		assert!(out.contains("HEALTHY"));
		// The result line still reports the full counts even though nothing is listed.
		assert!(out.contains("2 passed"));
		assert!(out.contains("1 skipped"));
	}

	#[test]
	fn render_plain_default_keeps_warn_broken_fail() {
		let raw = vec![pass("a"), warn("b"), broken("c"), fail("d"), skip("e")];
		let sorted = filter_and_sort(&raw, true);
		let overall =
			OverallResult::from_checks(&raw.iter().map(|o| o.check.clone()).collect::<Vec<_>>());
		let mut buf = Vec::new();
		render_plain(
			&mut buf,
			&sorted,
			false,
			overall,
			&SweepSource::Local,
			false,
		)
		.unwrap();
		let out = String::from_utf8(buf).unwrap();
		assert!(out.contains("WARN"));
		assert!(out.contains("BRKN"));
		assert!(out.contains("FAIL"));
		assert!(!out.contains("PASS"));
		assert!(!out.contains("SKIP"));
		// Order: warn (b), broken (c), fail (d)
		let warn_pos = out.find("WARN").unwrap();
		let broken_pos = out.find("BRKN").unwrap();
		let fail_pos = out.find("FAIL").unwrap();
		assert!(warn_pos < broken_pos);
		assert!(broken_pos < fail_pos);
	}

	#[test]
	fn render_plain_no_server_id_header() {
		let raw = vec![pass("a")];
		let sorted = filter_and_sort(&raw, true);
		let overall =
			OverallResult::from_checks(&raw.iter().map(|o| o.check.clone()).collect::<Vec<_>>());
		let mut buf = Vec::new();
		render_plain(&mut buf, &sorted, true, overall, &SweepSource::Local, false).unwrap();
		let out = String::from_utf8(buf).unwrap();
		assert!(!out.contains("server-id"));
		assert!(!out.contains("Server:"));
	}

	#[test]
	fn render_plain_includes_source_note_for_daemon_streamed() {
		let raw = vec![pass("a")];
		let sorted = filter_and_sort(&raw, true);
		let overall =
			OverallResult::from_checks(&raw.iter().map(|o| o.check.clone()).collect::<Vec<_>>());
		let mut buf = Vec::new();
		render_plain(
			&mut buf,
			&sorted,
			false,
			overall,
			&SweepSource::DaemonStreamed,
			false,
		)
		.unwrap();
		let out = String::from_utf8(buf).unwrap();
		assert!(out.contains("alertd daemon"));
	}

	#[test]
	fn render_plain_labels_local_sweeps_as_local() {
		let raw = vec![pass("a")];
		let sorted = filter_and_sort(&raw, true);
		let overall =
			OverallResult::from_checks(&raw.iter().map(|o| o.check.clone()).collect::<Vec<_>>());
		let mut buf = Vec::new();
		render_plain(
			&mut buf,
			&sorted,
			false,
			overall,
			&SweepSource::Local,
			false,
		)
		.unwrap();
		let out = String::from_utf8(buf).unwrap();
		assert!(out.contains("computed locally"));
	}

	#[test]
	fn check_line_shows_summary_and_reason() {
		let outcome = on(Check::warning("time_sync", "clock drifting", "offset 3s"));
		let mut buf = Vec::new();
		write_check_line(&mut buf, &outcome, "machine:time_sync", 17, false).unwrap();
		let out = String::from_utf8(buf).unwrap();
		let lines: Vec<&str> = out.lines().collect();
		assert_eq!(lines.len(), 2, "{out}");
		assert!(lines[0].contains("clock drifting"), "{out}");
		assert!(lines[1].trim() == "offset 3s", "{out}");
	}

	#[test]
	fn check_line_omits_an_empty_reason() {
		let outcome = on(Check::warning("time_sync", "clock drifting", ""));
		let mut buf = Vec::new();
		write_check_line(&mut buf, &outcome, "machine:time_sync", 17, false).unwrap();
		let out = String::from_utf8(buf).unwrap();
		assert_eq!(out.lines().count(), 1, "{out}");
	}

	#[test]
	fn result_line_always_lists_every_count() {
		let results = vec![broken("a"), skip("b"), pass("c")];
		let overall = OverallResult::from_checks(
			&results.iter().map(|o| o.check.clone()).collect::<Vec<_>>(),
		);
		let mut buf = Vec::new();
		write_result_line(&mut buf, &results, overall, false).unwrap();
		let out = String::from_utf8(buf).unwrap();
		assert!(out.contains("1 passed"));
		assert!(out.contains("0 failed"));
		assert!(out.contains("0 warnings"));
		assert!(out.contains("1 broken"));
		assert!(out.contains("1 skipped"));
		assert!(out.contains("DEGRADED"));
	}
}
