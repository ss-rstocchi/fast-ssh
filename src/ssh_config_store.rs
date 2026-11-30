use crate::database::{FileDatabase, HostDatabaseEntry};
use anyhow::{format_err, Context, Result};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::Debug;
use std::fs;
use std::path::{Path, PathBuf};

// Constants for group names
pub const RECENTS_GROUP: &str = "Recents";
pub const OTHERS_GROUP: &str = "Others";
const RECENTS_LIMIT: usize = 20;
/// Maximum `Include` nesting, same limit as OpenSSH.
const MAX_INCLUDE_DEPTH: usize = 16;

/// Options of a single host, in file order, with keys as written.
#[derive(Debug, Clone, Default)]
pub struct HostConfig {
    options: Vec<(String, String)>,
}

impl HostConfig {
    /// Value of `key` (case-insensitive). Like OpenSSH, the first value wins.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.options.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn insert(&mut self, key: &str, value: &str) {
        if self
            .options
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case(key) && v == value)
        {
            return;
        }
        self.options.push((key.to_string(), value.to_string()));
    }
}

/// A concrete (non-wildcard) host parsed from the SSH config.
#[derive(Debug)]
struct ParsedHost {
    name: String,
    config: HostConfig,
    comment: Option<String>,
}

/// Lenient SSH config parser: unknown options, global options, `Match`
/// blocks and malformed lines are tolerated instead of failing the whole
/// file, `Host` lines with several patterns yield one host per concrete
/// pattern, and `Include` directives are followed.
struct ConfigParser {
    home: PathBuf,
    hosts: Vec<ParsedHost>,
    index: HashMap<String, usize>,
    /// Files currently being parsed in the active `Include` chain, used to
    /// break include cycles without duplicating directives.
    active_includes: Vec<PathBuf>,
}

impl ConfigParser {
    fn new(home: &Path) -> ConfigParser {
        ConfigParser {
            home: home.to_path_buf(),
            hosts: Vec::new(),
            index: HashMap::new(),
            active_includes: Vec::new(),
        }
    }

    /// `enclosing` are the hosts of the block an `Include` appeared in;
    /// options before the first `Host` line of an included file apply to
    /// them, as in OpenSSH.
    fn parse(&mut self, contents: &str, depth: usize, enclosing: &[usize]) {
        // Hosts the current block applies to; empty for global options and
        // `Match` blocks, whose options are ignored.
        let mut current: Vec<usize> = enclosing.to_vec();
        // Full-line comments immediately preceding a `Host` line.
        let mut comment = String::new();

        for line in contents.lines() {
            let trimmed = line.trim();

            if let Some(text) = trimmed.strip_prefix('#') {
                if !comment.is_empty() {
                    comment.push('\n');
                }
                comment.push_str(text.trim());
                continue;
            }

            let Some((key, value)) = split_directive(trimmed) else {
                comment.clear();
                continue;
            };

            if key.eq_ignore_ascii_case("host") {
                let comment = Some(std::mem::take(&mut comment)).filter(|c| !c.is_empty());
                current.clear();
                for pattern in value
                    .split_whitespace()
                    .filter(|pattern| is_concrete_host(pattern))
                {
                    let idx = self.entry(pattern, comment.as_deref());
                    if !current.contains(&idx) {
                        current.push(idx);
                    }
                }
                continue;
            }

            comment.clear();

            if key.eq_ignore_ascii_case("match") {
                current.clear();
            } else if key.eq_ignore_ascii_case("include") {
                if depth < MAX_INCLUDE_DEPTH {
                    for path in self.include_paths(value) {
                        self.parse_file(&path, depth + 1, &current);
                    }
                }
            } else {
                for &idx in &current {
                    self.hosts[idx].config.insert(key, value);
                }
            }
        }
    }

    fn parse_file(&mut self, path: &Path, depth: usize, enclosing: &[usize]) {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if self.active_includes.contains(&canonical) {
            return;
        }

        match fs::read_to_string(path) {
            Ok(contents) => {
                self.active_includes.push(canonical);
                self.parse(&contents, depth, enclosing);
                self.active_includes.pop();
            }
            // Like OpenSSH, a missing include is not an error
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("Warning: could not read {}: {}", path.display(), e),
        }
    }

    /// Index of the host named `name`, created on first sight. A repeated
    /// `Host` block appends to the existing entry.
    fn entry(&mut self, name: &str, comment: Option<&str>) -> usize {
        if let Some(&idx) = self.index.get(name) {
            let host = &mut self.hosts[idx];
            if host.comment.is_none() {
                host.comment = comment.map(str::to_string);
            }
            return idx;
        }

        let idx = self.hosts.len();
        self.hosts.push(ParsedHost {
            name: name.to_string(),
            config: HostConfig::default(),
            comment: comment.map(str::to_string),
        });
        self.index.insert(name.to_string(), idx);
        idx
    }

    /// Files named by an `Include` value. Relative paths are resolved against
    /// `~/.ssh`; wildcards are supported in the file name.
    fn include_paths(&self, value: &str) -> Vec<PathBuf> {
        let ssh_dir = self.home.join(".ssh");

        value
            .split_whitespace()
            .flat_map(|raw| {
                let path = match raw.strip_prefix("~/") {
                    Some(rest) => self.home.join(rest),
                    None if Path::new(raw).is_absolute() => PathBuf::from(raw),
                    None => ssh_dir.join(raw),
                };
                expand_file_glob(path)
            })
            .collect()
    }
}

/// Splits a config line into `(keyword, arguments)`, dropping trailing
/// comments. Keyword and arguments are separated by whitespace and/or a
/// single `=`, as in OpenSSH; later `=` signs belong to the value.
fn split_directive(line: &str) -> Option<(&str, &str)> {
    let line = strip_trailing_comment(line).trim();
    if line.is_empty() {
        return None;
    }

    let key_end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let (key, rest) = line.split_at(key_end);
    let rest = rest.trim_start();
    let value = rest.strip_prefix('=').unwrap_or(rest).trim_start();

    Some((key, value))
}

/// Cuts the line at a `#` that starts a word.
fn strip_trailing_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &line[..i];
        }
    }
    line
}

/// Whether a `Host` pattern names a single host one can connect to.
fn is_concrete_host(pattern: &str) -> bool {
    !pattern.contains(['*', '?', '!'])
}

/// Expands `*` / `?` in any path component, sorted like glob(3), skipping
/// directories when globbed so `Include config.d/*` does not warn on subdirs.
fn expand_file_glob(path: PathBuf) -> Vec<PathBuf> {
    let has_glob = path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|s| s.contains(['*', '?']))
    });
    if !has_glob {
        return vec![path];
    }

    let mut current: Vec<PathBuf> = vec![PathBuf::new()];
    for component in path.components() {
        let pattern = component
            .as_os_str()
            .to_str()
            .filter(|s| s.contains(['*', '?']));

        if let Some(pattern) = pattern {
            let mut next = Vec::new();
            for base in &current {
                let dir = if base.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    base.as_path()
                };
                let Ok(entries) = fs::read_dir(dir) else {
                    continue;
                };
                let mut matched: Vec<PathBuf> = entries
                    .filter_map(|entry| entry.ok())
                    .filter(|entry| {
                        entry.file_name().to_str().is_some_and(|name| {
                            // glob(3) does not let wildcards match a leading dot
                            (!name.starts_with('.') || pattern.starts_with('.'))
                                && wildcard_match(pattern, name)
                        })
                    })
                    .map(|entry| entry.path())
                    .collect();
                matched.sort();
                next.extend(matched);
            }
            current = next;
            if current.is_empty() {
                break;
            }
        } else {
            for base in &mut current {
                base.push(component);
            }
        }
    }

    current.into_iter().filter(|p| p.is_file()).collect()
}

/// Iterative glob matcher over Unicode chars (`*` matches 0+ chars, `?`
/// matches 1 char) in O(n*m) worst-case time without recursion.
fn wildcard_match(pattern: &str, name: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = name.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0;

    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star_p = Some(p);
            star_t = t;
            p += 1;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }

    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

#[derive(Debug, Clone)]
pub struct SshGroupItem {
    pub name: String,
    pub full_name: String,
    pub connection_count: i64,
    pub last_used: i64,
    pub host_config: HostConfig,
    pub comment: Option<String>,
}

impl SshGroupItem {
    /// Group named in `full_name` (`group/name`), `None` for ungrouped hosts,
    /// an empty group as in `/name`, and the reserved `Others` group.
    pub fn group(&self) -> Option<&str> {
        self.full_name
            .split_once('/')
            .map(|(group, _)| group)
            .filter(|group| !group.is_empty() && *group != OTHERS_GROUP)
    }

    /// Char offset of the short `name` within `full_name`.
    #[cfg(test)]
    pub fn name_offset(&self) -> usize {
        self.full_name.chars().count() - self.name.chars().count()
    }
}

#[derive(Debug)]
pub struct SshGroup {
    pub name: String,
    pub items: Vec<SshGroupItem>,
}

#[derive(Debug)]
pub struct SshConfigStore {
    pub groups: Vec<SshGroup>,
}

impl SshConfigStore {
    pub fn new(db: &FileDatabase) -> Result<SshConfigStore> {
        let home =
            dirs::home_dir().ok_or_else(|| format_err!("Could not determine home directory"))?;
        let config_path = home.join(".ssh").join("config");

        let contents = fs::read_to_string(&config_path)
            .with_context(|| format!("Could not read SSH config at {}", config_path.display()))?;

        let mut parser = ConfigParser::new(&home);
        if let Ok(canonical) = fs::canonicalize(&config_path) {
            parser.active_includes.push(canonical);
        }
        parser.parse(&contents, 0, &[]);

        let groups = create_ssh_groups(db, parser.hosts);

        if groups.is_empty() {
            return Err(format_err!("Your configuration file contains no entries (or only wildcards) ! Please add at least one."));
        }

        Ok(SshConfigStore { groups })
    }
}

fn create_ssh_groups(db: &FileDatabase, hosts: Vec<ParsedHost>) -> Vec<SshGroup> {
    let mut groups: Vec<SshGroup> = vec![SshGroup {
        name: OTHERS_GROUP.to_string(),
        items: Vec::new(),
    }];
    let mut group_indices: HashMap<String, usize> = HashMap::new();
    group_indices.insert(OTHERS_GROUP.to_string(), 0);

    let db_entries: Vec<HostDatabaseEntry> = db
        .read_entries(|entries| {
            hosts
                .iter()
                .map(|host| entries.get(&host.name).copied().unwrap_or_default())
                .collect()
        })
        .unwrap_or_else(|e| {
            eprintln!("Warning: Failed to read database entries: {}", e);
            vec![HostDatabaseEntry::default(); hosts.len()]
        });

    for (host, host_entry) in hosts.into_iter().zip(db_entries) {
        let (group_name, item_name) = match host.name.split_once('/') {
            // `Host /name` has no group to show
            Some(("", item_name)) => (OTHERS_GROUP, item_name.to_string()),
            Some((group_name, item_name)) => (group_name, item_name.to_string()),
            None => (OTHERS_GROUP, host.name.clone()),
        };

        let group_index = match group_indices.get(group_name) {
            Some(&index) => index,
            None => {
                let index = groups.len();
                group_indices.insert(group_name.to_string(), index);
                groups.push(SshGroup {
                    name: group_name.to_string(),
                    items: Vec::new(),
                });
                index
            }
        };

        let group_item = SshGroupItem {
            name: item_name,
            full_name: host.name,
            connection_count: host_entry.connection_count,
            last_used: host_entry.last_used_date,
            host_config: host.config,
            comment: host.comment,
        };
        groups[group_index].items.push(group_item);
    }

    let mut groups: Vec<SshGroup> = groups.into_iter().filter(|g| !g.items.is_empty()).collect();
    groups.sort_by_cached_key(|a| a.name.to_lowercase());
    for group in &mut groups {
        group.items.sort_by_cached_key(|a| a.name.to_lowercase());
    }

    // Create "Recents" group from used items
    let mut all_used_items: Vec<SshGroupItem> = groups
        .iter()
        .flat_map(|g| g.items.iter().filter(|i| i.last_used > 0).cloned())
        .collect();

    if !all_used_items.is_empty() {
        all_used_items.sort_unstable_by_key(|b| Reverse(b.last_used));
        all_used_items.truncate(RECENTS_LIMIT);

        groups.insert(
            0,
            SshGroup {
                name: RECENTS_GROUP.to_string(),
                items: all_used_items,
            },
        );
    }

    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn parse(contents: &str) -> Vec<ParsedHost> {
        let mut parser = ConfigParser::new(Path::new("/nonexistent"));
        parser.parse(contents, 0, &[]);
        parser.hosts
    }

    fn names(hosts: &[ParsedHost]) -> Vec<&str> {
        hosts.iter().map(|h| h.name.as_str()).collect()
    }

    fn temp_home() -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "fast_ssh_home_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(home.join(".ssh").join("config.d")).unwrap();
        home
    }

    #[test]
    fn test_split_directive() {
        assert_eq!(split_directive("Host alpha"), Some(("Host", "alpha")));
        assert_eq!(split_directive("host=alpha"), Some(("host", "alpha")));
        assert_eq!(split_directive("Host = alpha"), Some(("Host", "alpha")));
        assert_eq!(
            split_directive("HostName\t192.0.2.1"),
            Some(("HostName", "192.0.2.1"))
        );
        assert_eq!(
            split_directive("Host alpha # trailing"),
            Some(("Host", "alpha"))
        );
        assert_eq!(
            split_directive("ProxyCommand ssh -o Foo=bar jump -W %h:%p"),
            Some(("ProxyCommand", "ssh -o Foo=bar jump -W %h:%p"))
        );
        assert_eq!(split_directive("Host"), Some(("Host", "")));
        assert_eq!(split_directive(""), None);
        assert_eq!(split_directive("# only a comment"), None);
    }

    #[test]
    fn test_parse_tolerates_global_options_and_unknown_keys() {
        let hosts = parse(
            "\
AddKeysToAgent yes
SomeFutureOption on
Host alpha
\tHostName\t192.0.2.1
    ProxyCommand ssh -o Foo=bar jump -W %h:%p
",
        );

        assert_eq!(names(&hosts), vec!["alpha"]);
        let config = &hosts[0].config;
        assert_eq!(config.get("hostname"), Some("192.0.2.1"));
        assert_eq!(
            config.get("ProxyCommand"),
            Some("ssh -o Foo=bar jump -W %h:%p")
        );
        assert_eq!(config.get("AddKeysToAgent"), None);
    }

    #[test]
    fn test_parse_splits_patterns_and_skips_wildcards() {
        let hosts = parse(
            "\
Host gamma delta web-? *.example.com !blocked
    User admin
",
        );

        assert_eq!(names(&hosts), vec!["gamma", "delta"]);
        assert!(hosts.iter().all(|h| h.config.get("user") == Some("admin")));
    }

    #[test]
    fn test_parse_ignores_match_blocks() {
        let hosts = parse(
            "\
Host alpha
    User first
Match host alpha
    User second
",
        );

        assert_eq!(hosts[0].config.get("User"), Some("first"));
        assert_eq!(hosts[0].config.iter().count(), 1);
    }

    #[test]
    fn test_parse_repeated_host_first_value_wins() {
        let hosts = parse(
            "\
Host alpha
    User first
Host alpha
    User second
    Port 2222
",
        );

        assert_eq!(names(&hosts), vec!["alpha"]);
        assert_eq!(hosts[0].config.get("User"), Some("first"));
        assert_eq!(hosts[0].config.get("Port"), Some("2222"));
    }

    #[test]
    fn test_parse_comments() {
        let hosts = parse(
            "\
# first host
# second line
Host alpha
    HostName 192.0.2.1

# lowercase directive
host beta

# multi pattern
Host gamma delta

# stale comment
Include does-not-exist
Host epsilon
",
        );

        let comment = |name: &str| {
            hosts
                .iter()
                .find(|h| h.name == name)
                .and_then(|h| h.comment.as_deref())
        };
        assert_eq!(comment("alpha"), Some("first host\nsecond line"));
        assert_eq!(comment("beta"), Some("lowercase directive"));
        assert_eq!(comment("gamma"), Some("multi pattern"));
        assert_eq!(comment("delta"), Some("multi pattern"));
        assert_eq!(comment("epsilon"), None);
    }

    #[test]
    fn test_parse_follows_includes() {
        let home = temp_home();
        let ssh_dir = home.join(".ssh");
        fs::write(ssh_dir.join("config.d").join("b.conf"), "Host bravo\n").unwrap();
        fs::write(ssh_dir.join("config.d").join("a.conf"), "Host alpha\n").unwrap();
        fs::write(ssh_dir.join("config.d").join(".hidden"), "Host hidden\n").unwrap();
        fs::write(ssh_dir.join("extra"), "Host extra\n").unwrap();
        // Self-include must not recurse forever
        fs::write(ssh_dir.join("loop"), "Include loop\nHost looped\n").unwrap();

        let mut parser = ConfigParser::new(&home);
        parser.parse(
            "Include config.d/*\nInclude ~/.ssh/extra missing\nInclude loop\nHost main\n",
            0,
            &[],
        );

        assert_eq!(
            names(&parser.hosts),
            vec!["alpha", "bravo", "extra", "looped", "main"]
        );

        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn test_parse_include_inside_host_block() {
        let home = temp_home();
        let ssh_dir = home.join(".ssh");
        fs::write(
            ssh_dir.join("web.conf"),
            "User deploy\nHost other\nPort 2222\n",
        )
        .unwrap();

        let mut parser = ConfigParser::new(&home);
        parser.parse(
            "Host web\n    Include web.conf\n    HostName 192.0.2.1\nMatch all\n    Include web.conf\n",
            0,
            &[],
        );

        let web = &parser.hosts[0];
        assert_eq!(web.name, "web");
        // Options at the top of the include apply to the enclosing host, and
        // the enclosing block continues after it
        assert_eq!(web.config.get("User"), Some("deploy"));
        assert_eq!(web.config.get("HostName"), Some("192.0.2.1"));
        assert_eq!(web.config.get("Port"), None);
        assert_eq!(parser.hosts[1].config.get("Port"), Some("2222"));
        // Inside `Match` the leading options go nowhere
        assert_eq!(web.config.iter().count(), 2);

        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn test_empty_group_is_ungrouped() {
        let item = SshGroupItem {
            name: "foo".to_string(),
            full_name: "/foo".to_string(),
            connection_count: 0,
            last_used: 0,
            host_config: HostConfig::default(),
            comment: None,
        };
        assert_eq!(item.group(), None);
        assert_eq!(item.name_offset(), 1);
    }

    #[test]
    fn test_wildcard_match() {
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("*.conf", "a.conf"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(!wildcard_match("*.conf", "a.cfg"));
        assert!(!wildcard_match("a?c", "ac"));
        // '?' matches a single Unicode character, not a single byte
        assert!(wildcard_match("host-?.conf", "host-é.conf"));
        assert!(!wildcard_match("host-?.conf", "host-ab.conf"));
        // Multiple stars do not blow up exponentially
        assert!(!wildcard_match(
            "*a*a*a*a*a*a*a*a*a*a*b",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
    }

    #[test]
    fn test_parse_glob_skips_dirs_and_supports_nested_globs() {
        let home = temp_home();
        let ssh_dir = home.join(".ssh");
        fs::create_dir_all(ssh_dir.join("config.d").join("sub")).unwrap();
        fs::write(ssh_dir.join("config.d").join("top.conf"), "Host top\n").unwrap();
        fs::write(
            ssh_dir.join("config.d").join("sub").join("nested.conf"),
            "Host nested\n",
        )
        .unwrap();

        let mut parser = ConfigParser::new(&home);
        parser.parse("Include config.d/*\nInclude config.d/*/*.conf\n", 0, &[]);

        assert_eq!(names(&parser.hosts), vec!["top", "nested"]);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn test_parse_deduplicates_options_on_loops_and_repeated_patterns() {
        let home = temp_home();
        let ssh_dir = home.join(".ssh");
        fs::write(
            ssh_dir.join("loop"),
            "Include loop\nHost looped\n    Port 2222\n",
        )
        .unwrap();

        let mut parser = ConfigParser::new(&home);
        parser.parse(
            "Include loop\nHost alpha alpha\n    User deploy\n    LocalForward 8080 127.0.0.1:80\n    LocalForward 9090 127.0.0.1:90\n",
            0,
            &[],
        );

        let looped = parser.hosts.iter().find(|h| h.name == "looped").unwrap();
        assert_eq!(looped.config.iter().count(), 1);

        let alpha = parser.hosts.iter().find(|h| h.name == "alpha").unwrap();
        assert_eq!(alpha.config.iter().count(), 3);

        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn test_others_prefix_is_ungrouped() {
        let item = SshGroupItem {
            name: "server".to_string(),
            full_name: "Others/server".to_string(),
            connection_count: 0,
            last_used: 0,
            host_config: HostConfig::default(),
            comment: None,
        };
        assert_eq!(item.group(), None);
        assert_eq!(item.name_offset(), 7);
    }
}
