use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use lpcli::{
    auth,
    client::{Collection, LaunchpadClient},
    error::LpError,
    git::{self, MergeProposal},
};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Merge a Launchpad proposal with an lpshipit-style message",
    subcommand_negates_reqs = true,
    args_conflicts_with_subcommands = true
)]
struct Args {
    #[command(subcommand)]
    command: Option<Subcommands>,

    /// Local or remote-tracking branch to merge.
    #[arg(required = true)]
    source: Option<String>,

    /// Restrict proposals to this Launchpad target repository or project.
    #[arg(long)]
    repo: Option<String>,

    /// Restrict proposals to this target remote (otherwise scan all remotes).
    #[arg(long)]
    remote: Option<String>,

    /// Launchpad source branch name, if different from the local branch name.
    #[arg(long)]
    source_branch: Option<String>,

    /// Select a proposal by its numeric ID if multiple proposals match.
    #[arg(long)]
    proposal: Option<u64>,

    /// Use public Launchpad data without loading lpcli credentials.
    #[arg(long)]
    public: bool,

    /// Print the message without merging.
    #[arg(long)]
    message_only: bool,

    /// Fetch the target branch's upstream and fast-forward before merging.
    #[arg(long, conflicts_with = "message_only")]
    update_base: bool,

    /// Open Git's editor to review the generated message.
    #[arg(long)]
    edit: bool,
}

#[derive(Debug, Subcommand)]
enum Subcommands {
    /// Authenticate with Launchpad using lpcli's credential store.
    Auth,
}

#[derive(Debug, Deserialize)]
struct Vote {
    is_pending: bool,
    reviewer_link: Option<String>,
    comment_link: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Comment {
    vote: Option<String>,
}

#[derive(Debug)]
struct Candidate {
    proposal: MergeProposal,
    raw: Value,
}

fn git_output(args: &[&str]) -> Result<String> {
    git_output_at(args, None)
}

fn git_output_at(args: &[&str], directory: Option<&std::path::Path>) -> Result<String> {
    let mut command = Command::new("git");
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let output = command.args(args).output().context("running git")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn update_base(
    target: &str,
    target_commit: &str,
    source_ref: &str,
    source_commit: &str,
    directory: Option<&std::path::Path>,
) -> Result<()> {
    let target_ref = format!("refs/heads/{target}");
    let upstream = |format| git_output_at(&["for-each-ref", format, &target_ref], directory);
    let remote = upstream("--format=%(upstream:remotename)")?;
    let remote_ref = upstream("--format=%(upstream:remoteref)")?;
    ensure!(
        !remote.is_empty() && !remote_ref.is_empty(),
        "target branch {target} has no configured upstream"
    );
    git_output_at(
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            &remote,
            &remote_ref,
        ],
        directory,
    )
    .context("fetching target branch upstream")?;
    let upstream_commit =
        git_output_at(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"], directory)?;
    ensure!(
        git_output_at(&["symbolic-ref", "--quiet", "--short", "HEAD"], directory)? == target
            && git_output_at(&["rev-parse", "--verify", "HEAD^{commit}"], directory)?
                == target_commit,
        "target branch changed while fetching its upstream"
    );
    ensure!(
        git_output_at(
            &["rev-parse", "--verify", &format!("{source_ref}^{{commit}}")],
            directory,
        )? == source_commit,
        "source branch changed while fetching the target upstream"
    );
    git_output_at(&["merge", "--ff-only", "--", &upstream_commit], directory)
        .context("fast-forwarding target branch")?;
    Ok(())
}

fn repository_path(input: &str) -> Result<String> {
    let path = if let Some(path) = input.strip_prefix("lp:") {
        path.to_owned()
    } else if input.contains("://") {
        let url = Url::parse(input).context("invalid repository URL")?;
        ensure!(
            matches!(
                url.host_str(),
                Some("git.launchpad.net" | "code.launchpad.net" | "launchpad.net")
            ),
            "not a Launchpad repository URL: {input}"
        );
        url.path().trim_start_matches('/').to_owned()
    } else if let Some((host, path)) = input.split_once(':') {
        let host = host.rsplit('@').next().unwrap_or(host);
        ensure!(
            host == "git.launchpad.net",
            "not a Launchpad repository URL: {input}"
        );
        path.trim_start_matches('/').to_owned()
    } else {
        input.trim_start_matches('/').to_owned()
    };
    let path = path.trim_end_matches('/');
    ensure!(
        !path.is_empty()
            && !path.contains('?')
            && !path.contains('#')
            && !path.split('/').any(|part| part == ".." || part == "."),
        "invalid Launchpad repository path"
    );
    Ok(path.to_owned())
}

fn source_branch(reference: &str) -> Result<&str> {
    if let Some(branch) = reference.strip_prefix("refs/heads/") {
        Ok(branch)
    } else if let Some(remote_ref) = reference.strip_prefix("refs/remotes/") {
        let (_, branch) = remote_ref
            .split_once('/')
            .context("invalid remote-tracking branch")?;
        Ok(branch)
    } else {
        bail!("source must resolve to a local or remote-tracking branch")
    }
}

fn api_link(link: &str) -> Result<&str> {
    let url = Url::parse(link).context("invalid Launchpad API link")?;
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("api.launchpad.net")
            && url.port().is_none()
            && url.path().starts_with("/devel/"),
        "unexpected Launchpad API link: {link}"
    );
    Ok(link)
}

fn person_name(link: &str) -> Result<&str> {
    api_link(link)?;
    let name = link
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('~');
    ensure!(!name.is_empty(), "missing Launchpad person name");
    Ok(name)
}

fn select_candidate(
    candidates: Vec<Candidate>,
    target_repos: &[&str],
    source: &str,
    target: &str,
    proposal_id: Option<u64>,
) -> Result<Candidate> {
    let matches = |item: &Candidate| {
        let p = &item.proposal;
        p.target_git_repository_link
            .as_deref()
            .is_some_and(|repo| target_repos.contains(&repo))
            && p.source_git_path
                .as_deref()
                .and_then(|p| p.strip_prefix("refs/heads/"))
                == Some(source)
            && p.target_git_path
                .as_deref()
                .and_then(|p| p.strip_prefix("refs/heads/"))
                == Some(target)
            && proposal_id
                .is_none_or(|id| p.self_link.as_deref().and_then(git::extract_mp_id) == Some(id))
            && matches!(p.queue_status.as_deref(), Some("Needs review" | "Approved"))
    };
    let matching: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, item)| matches(item).then_some(index))
        .collect();
    if matching.is_empty() {
        let close_matches = candidates
            .iter()
            .filter(|item| {
                let p = &item.proposal;
                let source_matches =
                    p.source_git_path.as_deref() == Some(format!("refs/heads/{source}").as_str());
                let target_matches =
                    p.target_git_path.as_deref() == Some(format!("refs/heads/{target}").as_str());
                p.target_git_repository_link
                    .as_deref()
                    .is_some_and(|repo| target_repos.contains(&repo))
                    && (source_matches || target_matches)
            })
            .take(5)
            .map(|item| {
                let p = &item.proposal;
                format!(
                    "\n  {} -> {} ({})",
                    p.source_git_path.as_deref().unwrap_or("?"),
                    p.target_git_path.as_deref().unwrap_or("?"),
                    p.web_link.as_deref().unwrap_or("URL unavailable")
                )
            })
            .collect::<String>();
        let close_matches = if close_matches.is_empty() {
            "\n  none found".to_owned()
        } else {
            close_matches
        };
        bail!(
            "no matching Needs review or Approved proposal for {source} into {target}\n\
             Target repositories: {}\n\
             Proposals returned: {}\n\
             Close matches (up to 5):{close_matches}\n\
             Check the target repository (--repo or --remote), Launchpad source branch (--source-branch), proposal ID, and credentials.",
            target_repos.join(", "),
            candidates.len()
        );
    }
    if matching.len() > 1 {
        let choices = matching
            .iter()
            .map(|index| {
                candidates[*index]
                    .proposal
                    .web_link
                    .as_deref()
                    .unwrap_or("(missing proposal URL)")
            })
            .collect::<Vec<_>>()
            .join("\n  ");
        bail!("multiple proposals match; select one with --proposal ID:\n  {choices}");
    }
    Ok(candidates
        .into_iter()
        .nth(matching[0])
        .expect("matching index"))
}

fn build_message(
    source: &str,
    target: &str,
    author: &str,
    reviewers: &[String],
    body: &str,
    web: &str,
) -> String {
    format!(
        "Merge {source} into {target} [a={author}] [r={}]\n\n{body}\n\nMP: {web}",
        reviewers.join(",")
    )
}

fn merge(
    source_ref: &str,
    message: &str,
    edit: bool,
    directory: Option<&std::path::Path>,
) -> Result<i32> {
    let mut command = Command::new("git");
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    command.args(["merge", "--no-ff", "-m", message]);
    if edit {
        command.arg("--edit");
    }
    let status = command
        .arg("--")
        .arg(source_ref)
        .status()
        .context("running git merge")?;
    Ok(status.code().unwrap_or(1))
}

async fn reviewers(client: &LaunchpadClient, candidate: &Candidate) -> Result<Vec<String>> {
    let votes_url = candidate.raw["votes_collection_link"]
        .as_str()
        .context("proposal is missing its votes collection")?;
    let votes: Vec<Vote> = Collection::fetch_all(client, api_link(votes_url)?).await?;
    let mut reviewers = Vec::new();
    for vote in votes {
        if vote.is_pending {
            continue;
        }
        let comment_url = vote
            .comment_link
            .as_deref()
            .context("completed review has no comment")?;
        let comment: Comment = client.get_url(api_link(comment_url)?).await?;
        if comment.vote.as_deref() == Some("Approve") {
            let reviewer = vote
                .reviewer_link
                .as_deref()
                .context("approved review has no reviewer")?;
            reviewers.push(person_name(reviewer)?.to_owned());
        }
    }
    reviewers.sort();
    Ok(reviewers)
}

async fn verify_source(
    client: &LaunchpadClient,
    proposal: &MergeProposal,
    local_commit: &str,
) -> Result<()> {
    let repository = proposal
        .source_git_repository_link
        .as_deref()
        .context("proposal has no source repository")?;
    let path = proposal
        .source_git_path
        .as_deref()
        .context("proposal has no source branch")?;
    let mut url = Url::parse(api_link(repository)?)?;
    url.query_pairs_mut()
        .append_pair("ws.op", "getRefByPath")
        .append_pair("path", path);
    let remote_ref: git::GitRef = client
        .get_url(url.as_str())
        .await
        .context("looking up the proposal's source branch")?;
    let remote_commit = remote_ref
        .commit_sha1
        .as_deref()
        .context("proposal source branch has no commit")?;
    ensure!(
        local_commit == remote_commit,
        "local source commit {local_commit} does not match the proposal's Launchpad branch ({remote_commit}); fetch the correct branch before merging"
    );
    Ok(())
}

async fn resolve_repository(client: &LaunchpadClient, input: &str) -> Result<git::GitRepository> {
    let path = repository_path(input)?;
    if path.contains("/+git/") || path.starts_with("+git/") || path.starts_with('~') {
        Ok(git::get_git_repository_by_unique_name(client, &path).await?)
    } else {
        Ok(git::get_default_git_repository(client, &path).await?)
    }
}

fn landing_targets(reference: &Value) -> Result<Option<&str>> {
    if reference.is_null() {
        return Ok(None);
    }
    let link = reference["landing_targets_collection_link"]
        .as_str()
        .context("source branch has no landing targets collection")?;
    Ok(Some(api_link(link)?))
}

async fn source_proposals(
    client: &LaunchpadClient,
    repository: &str,
    source: &str,
) -> Result<Vec<Candidate>> {
    let mut url = Url::parse(api_link(repository)?)?;
    url.query_pairs_mut()
        .append_pair("ws.op", "getRefByPath")
        .append_pair("path", &format!("refs/heads/{source}"));
    let reference: Value = match client.get_url(url.as_str()).await {
        Ok(reference) => reference,
        Err(LpError::NotFound(_)) => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let Some(landing_targets) = landing_targets(&reference)? else {
        return Ok(Vec::new());
    };
    let proposals: Vec<Value> = Collection::fetch_all(client, landing_targets).await?;
    proposals
        .into_iter()
        .map(|raw| {
            Ok(Candidate {
                proposal: serde_json::from_value(raw.clone())?,
                raw,
            })
        })
        .collect()
}

async fn discover_proposals(
    client: &LaunchpadClient,
    source_ref: &str,
    source: &str,
) -> Result<(Vec<Candidate>, Vec<String>)> {
    let source_remote = if let Some(reference) = source_ref.strip_prefix("refs/remotes/") {
        reference
            .split_once('/')
            .map(|(remote, _)| remote.to_owned())
    } else {
        let remote = git_output(&[
            "for-each-ref",
            "--format=%(upstream:remotename)",
            source_ref,
        ])?;
        (!remote.is_empty() && remote != ".").then_some(remote)
    };
    let mut repositories = Vec::new();
    for remote in git_output(&["remote"])?.lines() {
        let url = git_output(&["remote", "get-url", remote])?;
        if repository_path(&url).is_err() {
            continue;
        }
        let repository = resolve_repository(client, &url)
            .await
            .with_context(|| format!("resolving Launchpad remote {remote}"))?;
        let link = repository
            .self_link
            .context("remote repository has no API link")?;
        api_link(&link)?;
        repositories.push((remote.to_owned(), link));
    }
    ensure!(
        !repositories.is_empty(),
        "no Launchpad remotes found; configure a Launchpad remote or use --repo"
    );
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (remote, repository) in &repositories {
        if source_remote
            .as_ref()
            .is_some_and(|source_remote| source_remote != remote)
        {
            continue;
        }
        for candidate in source_proposals(client, repository, source)
            .await
            .with_context(|| format!("discovering proposals for {remote}/{source}"))?
        {
            if seen.insert(candidate.proposal.self_link.clone()) {
                candidates.push(candidate);
            }
        }
    }
    let target_repos = repositories.into_iter().map(|(_, link)| link).collect();
    Ok((candidates, target_repos))
}

async fn run(args: Args) -> Result<i32> {
    if let Some(Subcommands::Auth) = args.command {
        auth::login()
            .await
            .context("authenticating with Launchpad")?;
        eprintln!("Successfully authenticated with Launchpad.");
        return Ok(0);
    }
    let source_arg = args.source.as_deref().context("missing source branch")?;
    ensure!(!source_arg.starts_with('-'), "source cannot start with '-'");
    let target = git_output(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .context("check out the target branch first")?;
    let source_ref = git_output(&["rev-parse", "--symbolic-full-name", "--verify", source_arg])?;
    let source = args
        .source_branch
        .as_deref()
        .unwrap_or(source_branch(&source_ref)?);
    ensure!(!source.is_empty(), "source branch cannot be empty");
    let source_commit =
        git_output(&["rev-parse", "--verify", &format!("{source_ref}^{{commit}}")])?;
    let target_commit = git_output(&["rev-parse", "--verify", "HEAD^{commit}"])?;

    let repo_input = match (&args.repo, &args.remote) {
        (Some(repo), _) => Some(repo.clone()),
        (None, Some(remote)) => Some(git_output(&["remote", "get-url", remote])?),
        (None, None) => None,
    };
    let credentials = if args.public {
        None
    } else {
        match auth::load_credentials() {
            Ok(creds) => Some(creds),
            Err(LpError::NotAuthenticated) => {
                eprintln!(
                    "No lpcli credentials found; using public Launchpad data (private proposals may be omitted)."
                );
                None
            }
            Err(error) => return Err(error.into()),
        }
    };
    let client = LaunchpadClient::new(credentials);
    let (candidates, target_repos) = if let Some(repo_input) = repo_input {
        let repository = resolve_repository(&client, &repo_input).await?;
        let target_repo = repository
            .self_link
            .as_deref()
            .context("repository has no API link")?;
        api_link(target_repo)?;
        let unique_name = repository
            .unique_name
            .as_deref()
            .context("repository has no unique name")?;
        let mut candidates = Vec::new();
        for status in ["Needs review", "Approved"] {
            let result = git::list_merge_proposals_raw(&client, unique_name, Some(status)).await?;
            let entries = result.raw["entries"]
                .as_array()
                .context("invalid proposal collection")?;
            ensure!(
                entries.len() == result.value.len(),
                "invalid proposal collection length"
            );
            candidates.extend(
                result
                    .value
                    .into_iter()
                    .zip(entries.iter().cloned())
                    .map(|(proposal, raw)| Candidate { proposal, raw }),
            );
        }
        (candidates, vec![target_repo.to_owned()])
    } else {
        discover_proposals(&client, &source_ref, source).await?
    };
    let target_repos: Vec<_> = target_repos.iter().map(String::as_str).collect();
    let selected = select_candidate(candidates, &target_repos, source, &target, args.proposal)?;
    let proposal = &selected.proposal;
    verify_source(&client, proposal, &source_commit).await?;
    let author = person_name(
        proposal
            .registrant_link
            .as_deref()
            .context("proposal has no registrant")?,
    )?;
    let web = proposal
        .web_link
        .as_deref()
        .context("proposal has no web URL")?;
    let body = proposal
        .commit_message
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(proposal.description.as_deref())
        .unwrap_or("");
    let reviewers = reviewers(&client, &selected).await?;
    let message = build_message(source, &target, author, &reviewers, body, web);

    if args.message_only {
        println!("{message}");
        return Ok(0);
    }
    ensure!(
        git_output(&["symbolic-ref", "--quiet", "--short", "HEAD"])? == target,
        "target branch changed while looking up the proposal"
    );
    ensure!(
        git_output(&["rev-parse", "--verify", "HEAD^{commit}"])? == target_commit,
        "target branch changed while looking up the proposal"
    );
    ensure!(
        git_output(&["rev-parse", "--verify", &format!("{source_ref}^{{commit}}")])?
            == source_commit,
        "source branch changed while looking up the proposal"
    );
    if args.update_base {
        update_base(&target, &target_commit, &source_ref, &source_commit, None)?;
    }
    eprintln!("Merging proposal: {web}");
    merge(&source_ref, &message, args.edit, None)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            eprintln!("git-lp-merge: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_auth_and_merge_invocations() {
        assert!(matches!(
            Args::try_parse_from(["git-lp-merge", "auth"])
                .unwrap()
                .command,
            Some(Subcommands::Auth)
        ));
        let args = Args::try_parse_from(["git-lp-merge", "feature", "--public"]).unwrap();
        assert_eq!(args.source.as_deref(), Some("feature"));
        assert!(args.public);
        assert!(Args::try_parse_from(["git-lp-merge"]).is_err());
        assert_eq!(
            Args::try_parse_from(["git-lp-merge", "refs/heads/auth"])
                .unwrap()
                .source
                .as_deref(),
            Some("refs/heads/auth")
        );
        assert!(
            Args::try_parse_from(["git-lp-merge", "feature", "--update-base", "--message-only"])
                .is_err()
        );
    }

    fn candidate(id: u64, source: &str, target_repo: &str) -> Candidate {
        let raw = json!({
            "self_link": format!("https://api.launchpad.net/devel/~alice/proj/+git/proj/+merge/{id}"),
            "web_link": format!("https://code.launchpad.net/~alice/proj/+git/proj/+merge/{id}"),
            "source_git_path": format!("refs/heads/{source}"),
            "target_git_path": "refs/heads/main",
            "target_git_repository_link": target_repo,
            "queue_status": "Needs review"
        });
        Candidate {
            proposal: serde_json::from_value(raw.clone()).unwrap(),
            raw,
        }
    }

    #[test]
    fn chooses_only_matching_target_and_source_and_rejects_ambiguity() {
        let repo = "https://api.launchpad.net/devel/~team/proj/+git/proj";
        let choices = vec![
            candidate(1, "feature", repo),
            candidate(2, "other", repo),
            candidate(3, "feature", "other"),
        ];
        let chosen = select_candidate(choices, &[repo], "feature", "main", None).unwrap();
        assert!(chosen.proposal.self_link.unwrap().ends_with("/1"));

        let choices = vec![candidate(1, "feature", repo), candidate(2, "feature", repo)];
        assert!(
            select_candidate(choices, &[repo], "feature", "main", None)
                .unwrap_err()
                .to_string()
                .contains("multiple proposals")
        );
        let choices = vec![candidate(1, "feature", repo), candidate(2, "feature", repo)];
        let chosen = select_candidate(choices, &[repo], "feature", "main", Some(2)).unwrap();
        assert!(chosen.proposal.self_link.unwrap().ends_with("/2"));
    }

    #[test]
    fn no_match_reports_searched_repository_and_nearby_proposals() {
        let repo = "https://api.launchpad.net/devel/~team/proj/+git/proj";
        let choices = vec![
            candidate(1, "launchpad-name", repo),
            candidate(2, "feature", "other"),
        ];
        let error = select_candidate(choices, &[repo], "local-name", "main", None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(repo));
        assert!(error.contains("Proposals returned: 2"));
        assert!(error.contains("refs/heads/launchpad-name -> refs/heads/main"));
        assert!(error.contains("/+merge/1"));
        assert!(!error.contains("/+merge/2"));
        assert!(error.contains("--source-branch"));
    }

    #[test]
    fn uses_proposal_target_among_remotes_not_origin_by_default() {
        let origin = "https://api.launchpad.net/devel/~me/proj/+git/proj";
        let upstream = "https://api.launchpad.net/devel/~team/proj/+git/proj";
        let chosen = select_candidate(
            vec![candidate(1, "feature", upstream)],
            &[origin, upstream],
            "feature",
            "main",
            None,
        )
        .unwrap();
        assert_eq!(
            chosen.proposal.target_git_repository_link.as_deref(),
            Some(upstream)
        );
        assert!(
            select_candidate(
                vec![candidate(1, "feature", upstream)],
                &[origin],
                "feature",
                "main",
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_closed_proposals_and_ambiguous_targets() {
        let origin = "https://api.launchpad.net/devel/~me/proj/+git/proj";
        let upstream = "https://api.launchpad.net/devel/~team/proj/+git/proj";
        let mut closed = candidate(1, "feature", upstream);
        closed.proposal.queue_status = Some("Merged".into());
        assert!(select_candidate(vec![closed], &[upstream], "feature", "main", None).is_err());
        let error = select_candidate(
            vec![
                candidate(1, "feature", origin),
                candidate(2, "feature", upstream),
            ],
            &[origin, upstream],
            "feature",
            "main",
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("multiple proposals"));
    }

    #[test]
    fn formats_the_lpshipit_message() {
        assert_eq!(
            build_message(
                "feature",
                "main",
                "alice",
                &["bob".into(), "zoe".into()],
                "One\n\nTwo",
                "https://code.launchpad.net/mp"
            ),
            "Merge feature into main [a=alice] [r=bob,zoe]\n\nOne\n\nTwo\n\nMP: https://code.launchpad.net/mp"
        );
    }

    #[test]
    fn understands_launchpad_remotes_and_branch_refs() {
        for remote in [
            "lp:~team/project/+git/repo",
            "https://git.launchpad.net/~team/project/+git/repo",
            "git+ssh://git.launchpad.net/~team/project/+git/repo",
            "git@git.launchpad.net:~team/project/+git/repo",
        ] {
            assert_eq!(repository_path(remote).unwrap(), "~team/project/+git/repo");
        }
        assert!(repository_path("https://example.com/repo").is_err());
        assert!(repository_path("lp:../repo").is_err());
        assert_eq!(
            source_branch("refs/remotes/origin/feat/one").unwrap(),
            "feat/one"
        );
        assert!(source_branch("refs/tags/feature").is_err());
    }

    #[test]
    fn rejects_untrusted_api_links() {
        assert!(api_link("https://api.launchpad.net/devel/~alice").is_ok());
        assert!(api_link("https://api.launchpad.net.evil.example/devel/~alice").is_err());
        assert!(api_link("http://api.launchpad.net/devel/~alice").is_err());
    }

    #[test]
    fn handles_missing_and_invalid_source_refs() {
        assert_eq!(landing_targets(&Value::Null).unwrap(), None);
        let link =
            "https://api.launchpad.net/devel/~alice/proj/+git/proj/+ref/feature/landing_targets";
        assert_eq!(
            landing_targets(&json!({"landing_targets_collection_link": link})).unwrap(),
            Some(link)
        );
        assert!(landing_targets(&json!({})).is_err());
        assert!(
            landing_targets(&json!({"landing_targets_collection_link": "https://example.com/"}))
                .is_err()
        );
    }

    #[test]
    fn creates_a_merge_commit_with_the_generated_message() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir.path())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["config", "core.hooksPath", "/dev/null"]);
        git(&["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&["switch", "-q", "-c", "feature"]);
        git(&["commit", "-q", "--allow-empty", "-m", "feature"]);
        git(&["switch", "-q", "main"]);
        let message = build_message(
            "feature",
            "main",
            "alice",
            &["bob".into()],
            "Description",
            "https://example.com/mp",
        );
        assert_eq!(
            merge("refs/heads/feature", &message, false, Some(dir.path())).unwrap(),
            0
        );
        assert_eq!(git(&["log", "-1", "--format=%B"]).trim(), message);
        assert_eq!(
            git(&["rev-list", "--parents", "-n", "1", "HEAD"])
                .split_whitespace()
                .count(),
            3
        );
    }

    #[test]
    fn updates_base_only_when_upstream_can_be_fast_forwarded() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        let local = dir.path().join("local");
        let other = dir.path().join("other");
        std::fs::create_dir(&local).unwrap();
        let git = |directory: &std::path::Path, args: &[&str]| {
            git_output_at(args, Some(directory)).unwrap()
        };
        git(
            dir.path(),
            &["init", "--bare", "-q", origin.to_str().unwrap()],
        );
        git(&local, &["init", "-q", "-b", "main"]);
        git(&local, &["config", "user.name", "Test"]);
        git(&local, &["config", "user.email", "test@example.com"]);
        git(&local, &["config", "commit.gpgsign", "false"]);
        git(&local, &["config", "core.hooksPath", "/dev/null"]);
        git(&local, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&local, &["branch", "feature"]);
        let base = git(&local, &["rev-parse", "HEAD"]);
        assert!(
            update_base("main", &base, "refs/heads/feature", &base, Some(&local))
                .unwrap_err()
                .to_string()
                .contains("no configured upstream")
        );
        git(
            &local,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&local, &["push", "-q", "-u", "origin", "main"]);
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                "-b",
                "main",
                origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        git(&other, &["config", "user.name", "Test"]);
        git(&other, &["config", "user.email", "test@example.com"]);
        git(&other, &["config", "commit.gpgsign", "false"]);
        git(&other, &["config", "core.hooksPath", "/dev/null"]);
        git(&other, &["commit", "-q", "--allow-empty", "-m", "upstream"]);
        git(&other, &["push", "-q"]);
        let upstream = git(&other, &["rev-parse", "HEAD"]);
        let err = update_base(
            "main",
            &base,
            "refs/remotes/origin/main",
            &base,
            Some(&local),
        )
        .unwrap_err();
        assert!(err.to_string().contains("source branch changed"));
        assert_eq!(git(&local, &["rev-parse", "HEAD"]), base);
        update_base("main", &base, "refs/heads/feature", &base, Some(&local)).unwrap();
        assert_eq!(git(&local, &["rev-parse", "HEAD"]), upstream);

        git(&local, &["commit", "-q", "--allow-empty", "-m", "local"]);
        let local_tip = git(&local, &["rev-parse", "HEAD"]);
        git(
            &other,
            &["commit", "-q", "--allow-empty", "-m", "upstream again"],
        );
        git(&other, &["push", "-q"]);
        assert!(
            update_base(
                "main",
                &local_tip,
                "refs/heads/feature",
                &base,
                Some(&local)
            )
            .is_err()
        );
        assert_eq!(git(&local, &["rev-parse", "HEAD"]), local_tip);
    }
}
