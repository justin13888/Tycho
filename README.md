# Tycho

Tycho records the GitHub star history of repositories you choose, yours or
anyone's, together with the numbers that help explain it: forks, contributors,
issues, releases, downloads, and traffic for your own. It shows how many people
**removed** their star each day, which GitHub does not.

It is one 4 MB container that collects once a day, stores plain text files, and
serves its own charts. It uses about 5 MB of memory and, for 100 busy
repositories, less than 10 MB of disk a year.

## How removed stars are found

GitHub only counts stars that still exist, by the day they were given. When
someone removes a star, the number for that old day silently drops. Tycho
fetches the whole series every day and stores the differences.

What this cannot show:

- **Dips before Tycho's first run.** Earlier history contains only stars that
  survived.
- **Stars given and removed between two runs.** Gained and lost are therefore
  lower bounds.
- **Why a star went away.** GitHub removing a spam account looks like a person
  removing their star.

If Tycho was down for some days, stars gained are still placed on the right day.
Stars lost are only known as a total for the gap, and the charts say so.

## Set up on Kubernetes

You need a default storage class, a Gateway, and an OpenID Connect server that
supports the FAPI 2.0 Security Profile with `private_key_jwt` and DPoP.

1. **Create a GitHub token** (see [below](#github-token)) and save it in a file
   named `github-token`.

2. **Create the sign-in key.** This writes the private key and prints the public
   JWKS:

   ```sh
   podman run --rm --user 0 -v "$PWD:/out:Z" ghcr.io/justin13888/tycho:0.1.0-rc.2 keygen /out/oidc-key.pem
   ```

3. **Register a client** with your OpenID Connect server:

   | Setting | Value |
   |---|---|
   | Client authentication | `private_key_jwt`, EdDSA (Ed25519), with the printed JWKS |
   | Redirect URI | `https://<your host>/auth/callback` |
   | Grant and scope | authorization code, `openid` |
   | Sender-constrained tokens | DPoP, EdDSA |

4. **Store both secrets**, then delete the two files:

   ```sh
   kubectl create namespace tycho
   kubectl -n tycho create secret generic tycho --from-file=github-token --from-file=oidc-key.pem
   ```

5. **Copy [`deploy/example/kustomization.yaml`](deploy/example/kustomization.yaml)**,
   change the values and `kubectl apply -k` it. Prometheus alerts and a
   `VolumeSnapshot` are optional components listed in it.

6. **Open the site and add repositories** under *Manage*. The history of each
   appears within a minute or so.

If you do not know your subject ID, sign in once: the refusal names it.

### Without Kubernetes

```sh
mkdir data
podman run -d --name tycho --user 0 -v ./data:/data:Z -p 127.0.0.1:8080:8080 \
  -e TYCHO_AUTH=none -e TYCHO_GITHUB_TOKEN ghcr.io/justin13888/tycho:0.1.0-rc.2
```

`TYCHO_AUTH=none` gives everyone who can connect full access, so keep it on
`127.0.0.1`.

## GitHub token

Create a [fine-grained token](https://github.com/settings/personal-access-tokens/new)
owned by your account:

- **Repository access:** all repositories.
- **Permissions:** *Metadata: read*, which is always included, and
  *Administration: read*. GitHub requires the second for traffic. If you do
  not want to grant it, set `TYCHO_TRAFFIC=off`; otherwise each of your own
  repositories is reported as failing.

A fine-grained token covers one user or organisation. For the traffic of an
organisation you administer, create another token with the organisation as its
resource owner and the same permissions, and name its file:
`TYCHO_GITHUB_OWNER_TOKEN_FILES=my-org=/secrets/github-token-my-org`. Tycho uses it
for that owner's repositories and the main token for all others.

Other people's public repositories need no extra permission. These tokens cannot
change anything. Tycho warns 30 days before the first of them expires. To replace it, update the
Kubernetes secret; no restart is needed.

## Choosing repositories

Use the *Manage* page, or the command line:

```sh
kubectl -n tycho exec deploy/tycho -- /tycho track owner/name 'owner/*'
kubectl -n tycho exec deploy/tycho -- /tycho untrack owner/name
kubectl -n tycho exec deploy/tycho -- /tycho list
```

`owner/*` means every public repository of that owner that is not a fork,
including future ones. Changes on the command line take effect at the next
collection, those on the page at once. Untracking keeps the recorded data.

## When something fails

Collection starts daily at 09:00 UTC, and at startup if the day is missing.
Failed parts are retried after 1, 2, 4 and then every 8 hours, and never keep
other repositories from being recorded. Star data that does not match GitHub's
own live count is rejected instead of being stored as a false dip.

Problems appear on the *Status* page, in the log and in `runs.tsv`. For alerts,
port 9090 serves `/metrics`; the optional Prometheus component includes rules for
missed collections and an expiring token. Do not expose that port.

## Backup and restore

Back up the volume with whatever your cluster uses. A copy taken at any moment is
valid, even in the middle of a collection.

To restore, put the files back while Tycho is stopped:

1. `kubectl -n tycho scale deploy/tycho --replicas=0`
2. Restore the volume `tycho`, either from a `VolumeSnapshot` (delete the claim
   and create it again with `dataSource` set to the snapshot) or by copying the
   files into it. They must be writable by user 65532.
3. `kubectl -n tycho scale deploy/tycho --replicas=1`

Tycho repairs an unfinished last line, collects the current day if it is missing,
and shows the days since the backup as a gap.

The files are plain tab-separated text, described in
[docs/FORMAT.md](docs/FORMAT.md) and in `FORMAT.md` next to the data. They stay
readable without Tycho. For example, stars lost per run date:

```sh
awk -F'\t' '!/^#/ { n = split($4, item, " "); lost = 0
  for (i = 1; i <= n; i++) { split(item[i], part, ":"); m = split(part[2], d, ",")
    for (j = 1; j <= m; j++) if (d[j] < 0) lost -= d[j] }
  print $1, lost }' repos/<id>/stars.tsv
```

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `TYCHO_GITHUB_TOKEN_FILE` or `TYCHO_GITHUB_TOKEN` | | GitHub token; the file is read again for every collection |
| `TYCHO_GITHUB_OWNER_TOKEN_FILES` | | Token files for single owners: `owner=/path`, separated by commas; also read again for every collection |
| `TYCHO_PUBLIC_URL` | | Where browsers reach Tycho, such as `https://tycho.example.com` |
| `TYCHO_OIDC_ISSUER` | | Issuer, exactly as the server spells it |
| `TYCHO_OIDC_CLIENT_ID` | | Client ID |
| `TYCHO_OIDC_KEY_FILE` | | Private key from `tycho keygen` |
| `TYCHO_OIDC_SUBJECTS` | | Who may sign in: `sub` values separated by commas |
| `TYCHO_CA_FILE` | public CAs | PEM file, if your sign-in server uses a private CA |
| `TYCHO_AUTH` | `oidc` | `none` turns sign-in off |
| `TYCHO_TRAFFIC` | `on` | `off` skips views, clones and referrers |
| `TYCHO_DATA` | `/data` | Data directory |
| `TYCHO_LISTEN`, `TYCHO_METRICS_LISTEN` | `0.0.0.0:8080`, `0.0.0.0:9090` | Addresses |

## Development

```sh
mise install && mise run setup   # tools and Git hooks
mise run test                    # all tests, no network needed
TYCHO_GITHUB_TOKEN=$(gh auth token) mise run run
cargo run --example simulate -- data 6 200   # invented data to look at
```

Commit messages must follow [Conventional Commits](https://www.conventionalcommits.org).
A local hook refuses others, and CI checks them again after a push. Every
push to `master` refreshes a release pull request; merging it tags the version
and publishes the image.
