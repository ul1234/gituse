// Finding the pull request of a commit on the host the repository was cloned from. GitHub and
// Bitbucket Server are known. The host is asked with curl, as the program has no HTTP client and
// the curl of Windows is there on every machine and trusts the certificates of the system.

use std::{
    io::Write,
    process::{Command, Stdio},
};

use super::BackendResult;
use crate::platform::hide_console;

/// A pull request that has a commit.
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequest {
    pub number: String,
    // OPEN, MERGED, DECLINED, closed ... as the host writes it
    pub state: String,
    pub title: String,
    pub url: String,
}

// The place the repository is on.
#[derive(Debug, PartialEq)]
enum Host {
    GitHub { owner: String, repo: String },
    Bitbucket { base: String, project: String, repo: String },
}

// The host and the repository of a remote URL, in any of the forms git takes:
// https://host/path.git, ssh://git@host:port/path.git and git@host:path.git.
fn parse_remote(url: &str) -> Option<Host> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);

    let (host, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => url.split_once(':')?,
    };
    // no user in front of the host, no port behind it
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    let path = path.trim_start_matches('/');

    if host == "github.com" {
        let (owner, repo) = path.split_once('/')?;
        return Some(Host::GitHub { owner: owner.to_owned(), repo: repo.to_owned() });
    }

    // the clone URLs of Bitbucket Server are .../scm/<project>/<repo>.git
    let path = path.strip_prefix("scm/").or_else(|| if host.contains("bitbucket") { Some(path) } else { None })?;
    let (project, repo) = path.split_once('/')?;
    Some(Host::Bitbucket { base: format!("https://{}", host), project: project.to_owned(), repo: repo.to_owned() })
}

// The text of the first "key": value of a JSON text, as it is written (escapes not resolved).
// The pull request is the first object the answers of the hosts have, and what is looked for is
// in front of the nested objects, so there is no need for a parser. Text that has the key in it
// has its quotes escaped and cannot be mistaken for a key.
fn field<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let pattern = format!("\"{}\":", key);
    let rest = json[json.find(&pattern)? + pattern.len()..].trim_start();

    if let Some(text) = rest.strip_prefix('"') {
        // up to the quote that is not escaped
        let mut escaped = false;
        for (i, c) in text.char_indices() {
            match c {
                '\\' => escaped = !escaped,
                '"' if !escaped => return Some(&text[..i]),
                _ => escaped = false,
            }
        }
        None
    } else {
        let end = rest.find(|c| matches!(c, ',' | '}' | ']')).unwrap_or(rest.len());
        Some(rest[..end].trim())
    }
}

// A JSON string as text to show: the common escapes are resolved.
fn unescape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            result.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 't' | 'r') => result.push(' '),
            Some(other) => result.push(other),
            None => (),
        }
    }
    result
}

// What a host says when it did not like the question, both of them in a "message".
fn failure(json: &str) -> String {
    unescape(field(json, "message").unwrap_or("the host did not give a list of pull requests"))
}

// The pull request that is the first object of an answer.
fn first_pull_request(json: &str, number: &str, url: String) -> PullRequest {
    PullRequest {
        number: number.to_owned(),
        state: field(json, "state").unwrap_or("").to_owned(),
        title: unescape(field(json, "title").unwrap_or("")),
        url,
    }
}

// The pull request in the answer of GitHub: a list, empty when the commit has none, or an object
// when something is wrong.
fn parse_github(json: &str) -> BackendResult<Option<PullRequest>> {
    if json.trim_start().starts_with('{') {
        return Err(failure(json));
    }
    Ok(match (field(json, "number"), field(json, "html_url")) {
        (Some(number), Some(url)) => Some(first_pull_request(json, number, url.to_owned())),
        _ => None,
    })
}

// The pull request in the answer of Bitbucket Server, which has no "id" unless there is a pull
// request in the "values".
fn parse_bitbucket(json: &str, base: &str, project: &str, repo: &str) -> BackendResult<Option<PullRequest>> {
    if json.contains("\"errors\":") {
        return Err(failure(json));
    }
    Ok(field(json, "id").map(|number| {
        first_pull_request(json, number, format!("{}/projects/{}/repos/{}/pull-requests/{}", base, project, repo, number))
    }))
}

// The user and the password git has for a host, as the credential helper of the user gives them.
// It must not ask anything: there is nobody to answer.
fn credentials(host: &str) -> Option<(String, String)> {
    let mut child = Command::new("git")
        .args(["credential", "fill"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(format!("protocol=https\nhost={}\n\n", host).as_bytes()).ok()?;
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)).map(str::to_owned);
    Some((value("username=")?, value("password=")?))
}

// The curl to run. On Windows the one of the system: another one on the PATH (the one that comes
// with Git for Windows) may not trust the certificate authority of a company.
fn curl_program() -> String {
    if cfg!(windows) {
        if let Ok(root) = std::env::var("SystemRoot") {
            let system_curl = format!(r"{}\System32\curl.exe", root);
            if std::path::Path::new(&system_curl).exists() {
                return system_curl;
            }
        }
    }
    "curl".to_owned()
}

// GET `url` with curl. The login goes in through the standard input, not the command line which
// other programs can read.
fn get(url: &str, headers: &[&str], login: Option<(String, String)>) -> BackendResult<String> {
    let mut command = Command::new(curl_program());
    command.args(["--silent", "--show-error", "--location", "--max-time", "20", "--config", "-"]);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = hide_console(&mut command).spawn().map_err(|error| format!("could not start curl: {}", error))?;

    // the lines of a curl config, a quote or a backslash in a value needs a backslash
    let quoted = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let mut config = format!("url = {}\n", quoted(url));
    for header in headers {
        config.push_str(&format!("header = {}\n", quoted(header)));
    }
    if let Some((user, password)) = login {
        config.push_str(&format!("user = {}\n", quoted(&format!("{}:{}", user, password))));
    }
    // dropping the standard input closes it, curl reads the config up to the end
    let written = child.stdin.take().map(|mut stdin| stdin.write_all(config.as_bytes()));
    if !matches!(written, Some(Ok(()))) {
        return Err("could not give the request to curl".to_owned());
    }

    let output = child.wait_with_output().map_err(|error| format!("could not wait for curl: {}", error))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// The first pull request that has the commit `sha` (all of it, not an abbreviation) in the
/// repository at `remote_url`. None when there is none, an error when the host is not known or
/// does not answer.
pub fn find(remote_url: &str, sha: &str) -> BackendResult<Option<PullRequest>> {
    let host = parse_remote(remote_url).ok_or_else(|| format!("the remote {} is not GitHub or Bitbucket", remote_url))?;

    match &host {
        Host::GitHub { owner, repo } => {
            // the first one is all that is used
            let url = format!("https://api.github.com/repos/{}/{}/commits/{}/pulls?per_page=1", owner, repo, sha);
            parse_github(&get(&url, &["Accept: application/vnd.github+json", "User-Agent: gituse"], None)?)
        }
        Host::Bitbucket { base, project, repo } => {
            let url =
                format!("{}/rest/api/1.0/projects/{}/repos/{}/commits/{}/pull-requests?limit=1", base, project, repo, sha);
            let login = credentials(base.trim_start_matches("https://"));
            parse_bitbucket(&get(&url, &[], login)?, base, project, repo)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_urls_of_the_hosts_are_understood() {
        let github = Some(Host::GitHub { owner: "ul1234".into(), repo: "gituse".into() });
        assert_eq!(parse_remote("https://github.com/ul1234/gituse.git"), github);
        assert_eq!(parse_remote("git@github.com:ul1234/gituse.git"), github);

        let bitbucket =
            Some(Host::Bitbucket { base: "https://bb.example.net".into(), project: "tm".into(), repo: "cue".into() });
        assert_eq!(parse_remote("https://bb.example.net/scm/tm/cue.git"), bitbucket);
        assert_eq!(parse_remote("https://user@bb.example.net:8443/scm/tm/cue.git"), bitbucket);
        assert_eq!(parse_remote("ssh://git@bb.example.net:7999/tm/cue.git"), None);
        let bitbucket =
            Some(Host::Bitbucket { base: "https://bitbucket.corp".into(), project: "tm".into(), repo: "cue".into() });
        assert_eq!(parse_remote("ssh://git@bitbucket.corp:7999/tm/cue.git"), bitbucket);
        assert_eq!(parse_remote("https://gitlab.com/a/b.git"), None);
    }

    #[test]
    fn fields_are_found_as_they_are_written() {
        let json = r#"{"size":2,"title":"a \"state\":\"x\" title","state":"MERGED","id": 7}"#;
        assert_eq!(field(json, "size"), Some("2"));
        assert_eq!(field(json, "id"), Some("7"));
        // the state in the title has its quotes escaped, the real one comes after it
        assert_eq!(field(json, "state"), Some("MERGED"));
        assert_eq!(unescape(field(json, "title").unwrap()), "a \"state\":\"x\" title");
        assert_eq!(field(json, "missing"), None);
    }

    #[test]
    fn bitbucket_answer_gives_the_first_pull_request() {
        let parse = |json| parse_bitbucket(json, "https://bb.example.net", "TM", "cue");
        let json = r#"{"size":2,"limit":10,"isLastPage":true,"values":[{"id":59716,"version":3,"title":"NFG-1: fix","description":"x","state":"MERGED","author":{"user":{"id":5}}},{"id":59000,"state":"OPEN"}],"start":0}"#;
        let pr = parse(json).unwrap().unwrap();
        assert_eq!(pr.number, "59716");
        assert_eq!(pr.state, "MERGED");
        assert_eq!(pr.title, "NFG-1: fix");
        assert_eq!(pr.url, "https://bb.example.net/projects/TM/repos/cue/pull-requests/59716");

        let none = r#"{"size":0,"limit":10,"isLastPage":true,"values":[],"start":0}"#;
        assert_eq!(parse(none), Ok(None));
        let error = r#"{"errors":[{"message":"Commit 'x' does not exist","exceptionName":"NoSuchCommit"}]}"#;
        assert_eq!(parse(error), Err("Commit 'x' does not exist".to_owned()));
    }

    #[test]
    fn github_answer_gives_the_first_pull_request() {
        let json = r#"[{"url":"u","id":123456,"html_url":"https://github.com/o/r/pull/7","number":7,"state":"closed","title":"Add it","user":{"html_url":"https://github.com/me"},"merge_commit_sha":"abc"}]"#;
        let pr = parse_github(json).unwrap().unwrap();
        assert_eq!((pr.number.as_str(), pr.state.as_str(), pr.title.as_str()), ("7", "closed", "Add it"));
        assert_eq!(pr.url, "https://github.com/o/r/pull/7");

        assert_eq!(parse_github("[]"), Ok(None));
        assert_eq!(parse_github(r#"{"message":"Not Found"}"#), Err("Not Found".to_owned()));
    }
}
