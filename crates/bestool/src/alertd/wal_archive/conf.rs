//! Reading a cluster's configuration files without asking the server.
//!
//! A stopped cluster can't say where its settings come from, so they are read
//! from `postgresql.conf` with the files it includes, then `postgresql.auto.conf`,
//! which postgres reads last and so lets override the rest.

// spec: WARC

use std::{
	collections::BTreeMap,
	fs, io,
	path::{Path, PathBuf},
};

use winnow::{
	ModalResult, Parser,
	ascii::{space0, space1},
	combinator::{alt, delimited, eof, opt, preceded},
	token::{any, take_while},
};

/// The deepest chain of includes followed, as postgres itself stops at ten.
const MAX_DEPTH: usize = 10;

/// What one line of a configuration file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
	/// Nothing, or only a comment.
	Blank,
	/// A setting, its name lower-cased as postgres compares them.
	Setting { name: String, value: String },
	/// An `include`, `include_if_exists` or `include_dir` directive.
	Include { kind: IncludeKind, path: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncludeKind {
	/// A file that must exist.
	File,
	/// A file that is skipped when absent.
	FileIfExists,
	/// Every `.conf` file in a directory.
	Dir,
}

/// Where a setting's winning value is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
	pub value: String,
	pub file: PathBuf,
}

/// The settings a cluster's files give, the last of each name winning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings(BTreeMap<String, Setting>);

impl Settings {
	pub fn get(&self, name: &str) -> Option<&Setting> {
		self.0.get(name)
	}

	/// The value of `name`, when it is set.
	pub fn value(&self, name: &str) -> Option<&str> {
		self.get(name).map(|setting| setting.value.as_str())
	}
}

fn quoted(input: &mut &str) -> ModalResult<String> {
	let mut out = String::new();
	'\''.parse_next(input)?;
	loop {
		match any.parse_next(input)? {
			'\'' => {
				if opt('\'').parse_next(input)?.is_some() {
					out.push('\'');
				} else {
					return Ok(out);
				}
			}
			'\\' => match any.parse_next(input)? {
				'n' => out.push('\n'),
				't' => out.push('\t'),
				'r' => out.push('\r'),
				'b' => out.push('\u{8}'),
				'f' => out.push('\u{c}'),
				other => out.push(other),
			},
			other => out.push(other),
		}
	}
}

fn bare(input: &mut &str) -> ModalResult<String> {
	take_while(1.., |c: char| !c.is_whitespace() && c != '#' && c != '\'')
		.map(str::to_owned)
		.parse_next(input)
}

fn value(input: &mut &str) -> ModalResult<String> {
	alt((quoted, bare)).parse_next(input)
}

fn name(input: &mut &str) -> ModalResult<String> {
	take_while(1.., |c: char| {
		c.is_ascii_alphanumeric() || c == '_' || c == '.'
	})
	.map(str::to_ascii_lowercase)
	.parse_next(input)
}

fn separator(input: &mut &str) -> ModalResult<()> {
	alt((delimited(space0, '=', space0).void(), space1.void())).parse_next(input)
}

fn comment(input: &mut &str) -> ModalResult<()> {
	(space0, '#', take_while(0.., |_| true))
		.void()
		.parse_next(input)
}

fn line_parser(input: &mut &str) -> ModalResult<Line> {
	let _ = space0.parse_next(input)?;
	if input.is_empty() || input.starts_with('#') {
		return Ok(Line::Blank);
	}
	let name = name.parse_next(input)?;
	let value = preceded(separator, value).parse_next(input)?;
	let _ = opt(comment).parse_next(input)?;
	let _ = space0.parse_next(input)?;
	eof.parse_next(input)?;
	let kind = match name.as_str() {
		"include" => Some(IncludeKind::File),
		"include_if_exists" => Some(IncludeKind::FileIfExists),
		"include_dir" => Some(IncludeKind::Dir),
		_ => None,
	};
	Ok(match kind {
		Some(kind) => Line::Include { kind, path: value },
		None => Line::Setting { name, value },
	})
}

/// Parse one line. A line that isn't valid postgres configuration, which
/// postgres would refuse to start on, reads as blank rather than failing the
/// whole file.
pub fn parse_line(line: &str) -> Line {
	line_parser
		.parse(line.trim_end_matches(['\r', '\n']))
		.unwrap_or(Line::Blank)
}

/// Read `main` and the files it includes, then `auto`.
///
/// A file that can't be read is skipped, as is an include that goes deeper than
/// postgres follows: what is returned is what could be found.
pub fn read(main: &Path, auto: &Path) -> Settings {
	let mut settings = Settings::default();
	read_file(main, &mut settings, 0);
	read_file(auto, &mut settings, 0);
	settings
}

fn read_file(path: &Path, settings: &mut Settings, depth: usize) {
	if depth >= MAX_DEPTH {
		return;
	}
	let Ok(text) = fs::read_to_string(path) else {
		return;
	};
	let base = path.parent().unwrap_or(Path::new("."));
	for line in text.lines() {
		match parse_line(line) {
			Line::Blank => {}
			Line::Setting { name, value } => {
				settings.0.insert(
					name,
					Setting {
						value,
						file: path.to_owned(),
					},
				);
			}
			Line::Include { kind, path: target } => {
				let target = base.join(target);
				match kind {
					IncludeKind::File | IncludeKind::FileIfExists => {
						read_file(&target, settings, depth + 1)
					}
					IncludeKind::Dir => {
						for file in conf_files(&target).unwrap_or_default() {
							read_file(&file, settings, depth + 1);
						}
					}
				}
			}
		}
	}
}

/// The `.conf` files in `dir` that `include_dir` reads, in name order and not
/// counting those whose names start with a dot.
fn conf_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
	let mut files: Vec<PathBuf> = fs::read_dir(dir)?
		.filter_map(Result::ok)
		.map(|entry| entry.path())
		.filter(|path| {
			path.file_name()
				.and_then(|name| name.to_str())
				.is_some_and(|name| name.ends_with(".conf") && !name.starts_with('.'))
		})
		.collect();
	files.sort();
	Ok(files)
}

/// All the lines of `text` that are settings, for tests and diagnostics.
#[cfg(test)]
fn lines(text: &str) -> Vec<Line> {
	text.lines().map(parse_line).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn setting(name: &str, value: &str) -> Line {
		Line::Setting {
			name: name.into(),
			value: value.into(),
		}
	}

	#[test]
	fn reads_each_form_a_setting_takes() {
		assert_eq!(
			lines(
				"\
archive_mode = on
archive_mode=on
archive_mode on
  archive_mode = 'on'   # trailing comment
ARCHIVE_COMMAND = 'cp %p /mnt/\\'server\\'/%f'
archive_command = 'it''s'
port = 5433#tight comment
"
			),
			vec![
				setting("archive_mode", "on"),
				setting("archive_mode", "on"),
				setting("archive_mode", "on"),
				setting("archive_mode", "on"),
				setting("archive_command", "cp %p /mnt/'server'/%f"),
				setting("archive_command", "it's"),
				setting("port", "5433"),
			]
		);
	}

	#[test]
	fn comments_and_blank_lines_are_blank() {
		assert_eq!(
			lines("\n   \n# archive_mode = on\n   # indented\n"),
			vec![Line::Blank; 4]
		);
	}

	#[test]
	fn an_invalid_line_reads_as_blank() {
		for bad in [
			"= on",
			"archive_mode =",
			"archive_mode = 'unterminated",
			"a = b c",
		] {
			assert_eq!(parse_line(bad), Line::Blank, "{bad:?}");
		}
	}

	#[test]
	fn includes_are_directives_not_settings() {
		assert_eq!(
			lines("include 'a.conf'\ninclude_if_exists = 'b.conf'\ninclude_dir 'conf.d'\n"),
			vec![
				Line::Include {
					kind: IncludeKind::File,
					path: "a.conf".into()
				},
				Line::Include {
					kind: IncludeKind::FileIfExists,
					path: "b.conf".into()
				},
				Line::Include {
					kind: IncludeKind::Dir,
					path: "conf.d".into()
				},
			]
		);
	}

	fn write(dir: &Path, name: &str, text: &str) {
		let path = dir.join(name);
		fs::create_dir_all(path.parent().unwrap()).unwrap();
		fs::write(path, text).unwrap();
	}

	#[test]
	fn includes_are_followed_and_the_last_setting_wins() {
		let dir = tempfile::tempdir().unwrap();
		write(
			dir.path(),
			"postgresql.conf",
			"\
port = 5433
archive_mode = off
include 'extra.conf'
include_if_exists 'missing.conf'
include_dir 'conf.d'
",
		);
		write(
			dir.path(),
			"extra.conf",
			"archive_mode = on\nwal_level = replica\n",
		);
		write(
			dir.path(),
			"conf.d/10-first.conf",
			"archive_command = 'first'\n",
		);
		write(
			dir.path(),
			"conf.d/20-second.conf",
			"archive_command = 'second'\n",
		);
		write(dir.path(), "conf.d/ignored.txt", "archive_library = 'x'\n");
		write(dir.path(), "conf.d/.hidden.conf", "archive_library = 'y'\n");

		let settings = read(
			&dir.path().join("postgresql.conf"),
			&dir.path().join("postgresql.auto.conf"),
		);
		assert_eq!(settings.value("port"), Some("5433"));
		assert_eq!(settings.value("archive_mode"), Some("on"));
		assert_eq!(settings.value("archive_command"), Some("second"));
		assert_eq!(settings.value("archive_library"), None);
		assert_eq!(
			settings.get("archive_mode").unwrap().file,
			dir.path().join("extra.conf")
		);
	}

	#[test]
	fn the_auto_conf_overrides_the_main_conf() {
		let dir = tempfile::tempdir().unwrap();
		write(dir.path(), "postgresql.conf", "archive_mode = off\n");
		write(dir.path(), "postgresql.auto.conf", "archive_mode = 'on'\n");
		let settings = read(
			&dir.path().join("postgresql.conf"),
			&dir.path().join("postgresql.auto.conf"),
		);
		assert_eq!(settings.value("archive_mode"), Some("on"));
		assert_eq!(
			settings.get("archive_mode").unwrap().file,
			dir.path().join("postgresql.auto.conf")
		);
	}

	#[test]
	fn an_include_loop_ends() {
		let dir = tempfile::tempdir().unwrap();
		write(
			dir.path(),
			"postgresql.conf",
			"include 'postgresql.conf'\nport = 1\n",
		);
		let settings = read(
			&dir.path().join("postgresql.conf"),
			&dir.path().join("postgresql.auto.conf"),
		);
		assert_eq!(settings.value("port"), Some("1"));
	}

	#[test]
	fn missing_files_give_no_settings() {
		let dir = tempfile::tempdir().unwrap();
		let settings = read(&dir.path().join("a"), &dir.path().join("b"));
		assert_eq!(settings, Settings::default());
	}
}
