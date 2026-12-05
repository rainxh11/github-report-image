# GitHub Report Image

An Axum service that turns a GitHub profile into one Takumi-rendered PNG. It shows weekly contributions, five account statistics, and up to 12 languages. The report uses Jellykit’s light palette and the Inter typeface. The example below was rendered by the container with sample data.

![Example report with three cards and 12 languages](docs/report-preview.png)

## Create a GitHub token

1. Sign in to the GitHub account you want to profile and open [Generate new personal access token (classic)](https://github.com/settings/tokens/new?description=GitHub%20Report%20Image&scopes=repo,read:user).
2. Give it a name and expiration. Select **repo** so GitHub returns private repository data and **read:user** so the GraphQL contribution collection can include private activity.
3. Generate the token. Put it in your local `.env` or your host's runtime secrets. Renew it before its expiration. For organization activity protected by SAML SSO, authorize the token under **Configure SSO** when the organization allows classic tokens.

A classic PAT with these scopes has broad access to repositories visible to your GitHub account. This service uses read-only GraphQL queries. The public PNG includes aggregate private activity, counts and language shares. It omits private repository names, links, and contents.

See [GitHub’s token instructions](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens) and [GitHub’s contribution collection reference](https://docs.github.com/en/graphql/reference/users#contributionscollection).

## Run with Docker Compose

```sh
cp .env.example .env
# Edit .env and enter GITHUB_TOKEN and GITHUB_REPO.
docker compose up -d
curl -fsS http://localhost:5000/healthz
curl -fsS http://localhost:5000/report.png -o report.png
```

To host with a reverse proxy, run `docker compose -f compose.coolify.yaml up -d` and route to `github-report:5000` from a proxy on the same Docker network. In Coolify, create a Docker Compose service with the contents of `compose.coolify.yaml`, set the runtime variables, and assign your HTTPS domain to the `github-report` service on port `5000`.

## Run with Docker

```sh
docker pull rainxh11/github-report-image:0.2.2
docker run -d --name github-report --restart unless-stopped \
  --env-file .env -p 5000:5000 rainxh11/github-report-image:0.2.2
```

The Alpine container runs as an unprivileged user and includes curl for its health check. Use `GITHUB_TOKEN_FILE` to supply the PAT as a runtime secret mounted at a readable path. If both token variables are set, the file takes precedence.

| Variable | Behavior |
| --- | --- |
| `GITHUB_TOKEN` | Classic GitHub personal access token. Required unless using `GITHUB_TOKEN_FILE`. |
| `GITHUB_TOKEN_FILE` | Optional path to a mounted file containing the PAT. |
| `GITHUB_REPO` | Use your login for all personally owned public and private repositories visible to the PAT. Use `login/repository` to narrow the repository count, stars and languages to one repository. Account activity and other stats still describe the profile. Compose defaults to `rainxh11`. |
| `EXCLUDED_LANGUAGES` | Case-insensitive, comma-separated GitHub language names. `default` filters styling, markup, data and prose using the bundled [GitHub Linguist classification](https://github.com/github-linguist/linguist/blob/main/lib/linguist/languages.yml). `default,Rust` also excludes Rust. `CSS,HTML` replaces the default list and an empty value disables the filter. |
| `CACHE_TTL_SECONDS` | Positive whole seconds between GitHub refreshes and PNG renders. Default `3600` (one hour). |
| `NO_COLOR` | Set a non-empty value such as `1` for plain-text request logs. |

The language card sums GitHub Linguist byte counts for owned non-fork repositories by default. Language percentages use all bytes that survive filtering. If more than 12 languages survive, the unlabeled part of the bar represents the remaining languages. Repository and star counts include owned forks. The contribution graph uses GitHub’s rolling one-year calendar, aggregated by week.

## Embed in a profile README

```markdown
![GitHub contribution graph, stats, and languages](https://report.example.com/report.png)
```

Both `/` and `/report.png` share one rendered PNG in a [Mini Moka](https://docs.rs/mini-moka/latest/mini_moka/) in-memory cache. The service generates the PNG at startup and refreshes it in the background after each TTL. Requests can use the previous image for up to 24 hours while a refresh is running or GitHub is unavailable. The service waits 60 seconds after a refresh failure before retrying. `/healthz` checks whether Axum is running. Docker uses `/readyz` to check that an image is available before routing traffic.

The image routes return a content-based `ETag` and `Cache-Control: public, max-age=…` using the time remaining in the cache. A matching `If-None-Match` on GET or HEAD returns `304 Not Modified` with the same ETag and cache policy. During a GitHub outage, cached fallback responses advertise a 60-second max age. A 503 response uses `Cache-Control: no-store`.

Request logs appear in `docker compose logs -f github-report` or `docker logs -f github-report`. Each line includes a UTC timestamp, method, path, status, and elapsed time, with ANSI colors enabled by default. Query strings, headers, and bodies are omitted.

## Build and test on Linux Docker

```sh
docker build --target test .
docker build -t rainxh11/github-report-image:0.2.2 .
docker run --rm rainxh11/github-report-image:0.2.2 demo > docs/report-preview.png
```

The Docker test target exercises the HTTP routes against simulated GitHub responses, including private repositories, pagination, cache reuse, and rate-limit errors. The [Postman collection](tests/report.postman_collection.json) checks a running instance’s health and PNG response.

Inter is distributed under the [SIL Open Font License](assets/Inter-OFL.txt). The bundled language classification comes from [GitHub Linguist under its MIT license](assets/Linguist-LICENSE.txt). The report’s color palette comes from [Jellykit](https://jellykit.site/).
