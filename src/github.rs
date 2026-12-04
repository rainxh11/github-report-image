use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use reqwest::{Client, header};
use serde::Deserialize;
use serde_json::{Value, json};

const PROFILE: &str = r#"
query ReportProfile($login: String!) {
  viewer { login }
  user(login: $login) {
    login name createdAt
    pullRequests { totalCount }
    issues { totalCount }
    contributionsCollection {
      totalCommitContributions
      totalRepositoriesWithContributedCommits
      contributionCalendar {
        totalContributions
        weeks { firstDay contributionDays { contributionCount } }
      }
    }
  }
}"#;

const OWNED: &str = r#"
query ReportRepos($login: String!, $after: String) {
  user(login: $login) {
    repositories(first: 50, after: $after, ownerAffiliations: [OWNER]) {
      pageInfo { hasNextPage endCursor }
      nodes {
        id isPrivate isFork stargazerCount
        languages(first: 100) {
          pageInfo { hasNextPage endCursor }
          edges { size node { name } }
        }
      }
    }
  }
}"#;

const REPO: &str = r#"
query ReportRepo($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    id isPrivate isFork stargazerCount
    languages(first: 100) {
      pageInfo { hasNextPage endCursor }
      edges { size node { name } }
    }
  }
}"#;

const MORE_LANGUAGES: &str = r#"
query ReportLanguages($id: ID!, $after: String!) {
  node(id: $id) {
    ... on Repository {
      languages(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        edges { size node { name } }
      }
    }
  }
}"#;

pub struct GitHub {
    client: Client,
    endpoint: String,
    login: String,
    repo: Option<String>,
    excluded: HashSet<String>,
}

pub struct Report {
    pub login: String,
    pub name: String,
    pub joined: DateTime<Utc>,
    pub contributions: u64,
    pub weeks: Vec<(NaiveDate, u64)>,
    pub public: u64,
    pub private: u64,
    pub single_repo: bool,
    pub stats: [u64; 5],
    pub languages: Vec<(String, f64)>,
}

impl GitHub {
    #[cfg(test)]
    pub(crate) fn with_test_endpoint(mut self, endpoint: String) -> Self {
        self.endpoint = endpoint;
        self
    }

    pub fn new(token: &str, target: &str, excludes: &str) -> Result<Self> {
        let (login, repo) = target
            .split_once('/')
            .map_or((target, None), |(owner, name)| (owner, Some(name)));
        ensure!(
            !login.is_empty()
                && login
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                && repo.is_none_or(|name| !name.is_empty()
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))),
            "GITHUB_REPO must be a GitHub login or login/repository"
        );
        let mut authorization = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow::anyhow!("GITHUB_TOKEN contains invalid characters"))?;
        authorization.set_sensitive(true);
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, authorization);
        let client = Client::builder()
            .default_headers(headers)
            .user_agent(concat!("github-report-image/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(25))
            .build()?;
        Ok(Self {
            client,
            endpoint: "https://api.github.com/graphql".into(),
            login: login.into(),
            repo: repo.map(String::from),
            excluded: exclusions(excludes),
        })
    }

    async fn query<T: serde::de::DeserializeOwned>(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<T> {
        let response = self
            .client
            .post(&self.endpoint)
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .context("contacting GitHub")?;
        ensure!(
            response.status().is_success(),
            "GitHub returned HTTP {}",
            response.status()
        );
        let result: GraphQl<T> = response.json().await.context("decoding GitHub response")?;
        ensure!(
            result.errors.is_empty(),
            "GitHub GraphQL rejected the report query or returned partial data"
        );
        result.data.context("GitHub returned no report data")
    }

    pub async fn report(&self) -> Result<Report> {
        let profile: ProfileData = self.query(PROFILE, json!({ "login": self.login })).await?;
        ensure!(
            profile.viewer.login.eq_ignore_ascii_case(&self.login),
            "GitHub token must belong to the configured account"
        );
        let profile = profile
            .user
            .context("configured GitHub account was not found")?;
        let mut public = 0;
        let mut private = 0;
        let mut stars = 0;
        let mut bytes = HashMap::new();
        let mut seen_repos = HashSet::new();
        for repo in self.repositories().await? {
            if !seen_repos.insert(repo.id.clone()) {
                continue;
            }
            if repo.is_private {
                private += 1;
            } else {
                public += 1;
            }
            stars += repo.stargazer_count;
            if let Some(mut languages) = repo
                .languages
                .filter(|_| !repo.is_fork || self.repo.is_some())
            {
                let mut cursors = HashSet::new();
                loop {
                    for edge in languages.edges {
                        *bytes.entry(edge.node.name).or_insert(0) += edge.size;
                    }
                    let Some(after) = languages.page_info.next()? else {
                        break;
                    };
                    ensure!(
                        cursors.insert(after.clone()),
                        "GitHub returned a repeated language cursor"
                    );
                    let more: ExtraLanguages = self
                        .query(MORE_LANGUAGES, json!({ "id": repo.id, "after": after }))
                        .await?;
                    languages = more
                        .node
                        .context("repository disappeared during language pagination")?
                        .languages;
                }
            }
        }
        let activity = profile.contributions_collection;
        let calendar = activity.contribution_calendar;
        let weeks = calendar
            .weeks
            .into_iter()
            .map(|week| {
                (
                    week.first_day,
                    week.contribution_days
                        .into_iter()
                        .map(|day| day.contribution_count)
                        .sum(),
                )
            })
            .collect();
        Ok(Report {
            name: profile
                .name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| profile.login.clone()),
            login: profile.login,
            joined: profile.created_at,
            contributions: calendar.total_contributions,
            weeks,
            public,
            private,
            single_repo: self.repo.is_some(),
            stats: [
                stars,
                activity.total_commit_contributions,
                profile.pull_requests.total_count,
                profile.issues.total_count,
                activity.total_repositories_with_contributed_commits,
            ],
            languages: rank_languages(bytes, &self.excluded),
        })
    }

    async fn repositories(&self) -> Result<Vec<Repository>> {
        if let Some(name) = &self.repo {
            let result: SingleRepo = self
                .query(REPO, json!({ "owner": self.login, "name": name }))
                .await?;
            return Ok(vec![
                result
                    .repository
                    .context("configured repository is missing or inaccessible")?,
            ]);
        }
        let mut repositories = Vec::new();
        let mut cursor = None;
        let mut cursors = HashSet::new();
        loop {
            let result: OwnedRepos = self
                .query(OWNED, json!({ "login": self.login, "after": cursor }))
                .await?;
            let page = result
                .user
                .context("configured GitHub account was not found")?
                .repositories;
            repositories.extend(page.nodes);
            let Some(next) = page.page_info.next()? else {
                return Ok(repositories);
            };
            ensure!(
                cursors.insert(next.clone()),
                "GitHub returned a repeated repository cursor"
            );
            cursor = Some(next);
        }
    }
}

fn exclusions(setting: &str) -> HashSet<String> {
    let mut excluded = HashSet::new();
    for name in setting
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if name.eq_ignore_ascii_case("default") {
            excluded.extend(
                include_str!("../assets/default-exclusions.txt")
                    .trim_start_matches('\u{feff}')
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_ascii_lowercase),
            );
        } else {
            excluded.insert(name.to_ascii_lowercase());
        }
    }
    excluded
}

fn rank_languages(bytes: HashMap<String, u64>, excluded: &HashSet<String>) -> Vec<(String, f64)> {
    let mut entries: Vec<_> = bytes
        .into_iter()
        .filter(|(name, bytes)| *bytes > 0 && !excluded.contains(&name.to_ascii_lowercase()))
        .collect();
    entries.sort_unstable_by(|(left, left_bytes), (right, right_bytes)| {
        right_bytes.cmp(left_bytes).then_with(|| left.cmp(right))
    });
    let total: u64 = entries.iter().map(|(_, bytes)| bytes).sum();
    entries
        .into_iter()
        .take(12)
        .map(|(name, bytes)| (name, bytes as f64 * 100.0 / total as f64))
        .collect()
}

#[derive(Deserialize)]
struct GraphQl<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct ProfileData {
    viewer: Login,
    user: Option<Profile>,
}
#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    login: String,
    name: Option<String>,
    created_at: DateTime<Utc>,
    pull_requests: Count,
    issues: Count,
    contributions_collection: Activity,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    total_commit_contributions: u64,
    total_repositories_with_contributed_commits: u64,
    contribution_calendar: Calendar,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Calendar {
    total_contributions: u64,
    weeks: Vec<Week>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Week {
    first_day: NaiveDate,
    contribution_days: Vec<Day>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Day {
    contribution_count: u64,
}

#[derive(Deserialize)]
struct SingleRepo {
    repository: Option<Repository>,
}
#[derive(Deserialize)]
struct OwnedRepos {
    user: Option<RepoOwner>,
}
#[derive(Deserialize)]
struct RepoOwner {
    repositories: RepoPage,
}
#[derive(Deserialize)]
struct ExtraLanguages {
    node: Option<RepoLanguages>,
}
#[derive(Deserialize)]
struct RepoLanguages {
    languages: Languages,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoPage {
    page_info: PageInfo,
    nodes: Vec<Repository>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    id: String,
    is_private: bool,
    is_fork: bool,
    stargazer_count: u64,
    languages: Option<Languages>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Languages {
    page_info: PageInfo,
    edges: Vec<LanguageEdge>,
}
#[derive(Deserialize)]
struct LanguageEdge {
    size: u64,
    node: Language,
}
#[derive(Deserialize)]
struct Language {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

impl PageInfo {
    fn next(self) -> Result<Option<String>> {
        if self.has_next_page {
            return self
                .end_cursor
                .context("GitHub pagination cursor is missing")
                .map(Some);
        }
        Ok(None)
    }
}
