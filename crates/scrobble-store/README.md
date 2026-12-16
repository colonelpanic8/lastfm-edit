# Tag-based playlists and Spotify

Use **Library → Tags** in Scrobble Scrubber to import Last.fm tags or add your
own. Choose an artist, album, or track to edit its personal tags and hide
unwanted tags. Select several tracks to add a tag to all of them. Click a tag
and choose **Make playlist** to start a new mix.

Use **Library → Playlists** for a one-off mix or a saved definition. Give it a
name, choose a ranking, and optionally filter by tags and listening history.
**Preview tracks** uses only the local library. Hover over a tag to see its
source and strength. On Linux, **Check Spotify matches** lets you review the
recordings before publishing. **Save mix** saves the filters for reuse or
scheduled refreshes. Publishing works with or without saving the mix.

For a family of playlists, put `{tag}` in the name, for example `My {tag} mix`.
Pick the minimum library size per tag and maximum number of playlists. Save
the group and select a generated mix in **Load saved mix**. The group uses
the most common eligible tags by distinct track count. A group adds its tag
to the required tags of each mix. Removing a definition leaves Spotify alone.

## Choose a track pool

Select **Track pool** in **Library → Playlists**. Each saved mix or group
remembers its own pool. Tag suggestions and group sizes use that pool.

| Pool | CLI | Which tracks qualify |
| --- | --- | --- |
| All scrobbles | `--pool scrobbles` | Tracks in your Last.fm history. This is the default for new and existing mixes. |
| Liked Songs only | `--pool liked-only` | Playable tracks saved in Spotify, including ones with no scrobbles. |
| Prefer liked | `--pool prefer-liked` | Matching likes first, then other scrobbled tracks. Your ranking applies within each set, before the artist cap and track limit. |

The first time you use a Spotify pool on Linux, choose **Connect Spotify & sync**
to grant read-only access to your library. Use **Sync Liked Songs** to refresh
the local copy. If you connected before this permission was added, reconnect
once with the same account. The equivalent CLI commands are

```sh
scrobble-store spotify login
scrobble-store spotify sync-likes
scrobble-store playlist 'Unplayed likes' --pool liked-only --max-plays 0
scrobble-store spotify mix 'Funk favorites' --pool prefer-liked --tag funk --save --dry-run
```

**Minimum plays** defaults to zero. Set it to 1 with **Liked Songs only** to
require both a like and a scrobble. Set **Maximum plays** to 0 to find songs
you haven't scrobbled. First and last play windows, positive minimum gaps and
Rediscover require a recorded play. Syncing likes never adds plays to your history.

Use the same pool selector in **Library → Tags** to browse, edit and import
community tags for just your likes or put them first in each batch.
**Make playlist** carries the selected pool and tag into the mix builder.
Your personal Last.fm tag import always covers the whole account.

Local previews use the last complete sync for your Spotify account. The CLI
refreshes likes once per `spotify mix`, `spotify saved` or `spotify sync` run that
needs them, including dry runs. If Spotify denies library access, a batch of
saved mixes still refreshes independent scrobble mixes and reports an error.

For a liked song the two Spotify pools use saved recording IDs directly.
**Liked Songs only** skips pinned versions outside the pool and rechecks each
recording with Spotify before writing. If any have been unliked, sync and
preview again. **Prefer liked** honors manual pins and searches the catalog for
the remaining scrobbled tracks.

## Import tags and preview locally

The CLI reads the local mirror selected by `--username` or `LASTFM_EDIT_USERNAME`.
Tag imports also need `LASTFM_EDIT_API_KEY`. Set `SCROBBLE_STORE_DIR` or
`--data-dir` for a nonstandard mirror location.

```sh
scrobble-store tags sync --limit 100 --personal
scrobble-store tags sync --kind artist --limit 250
scrobble-store tags sync --pool liked-only --limit 100
scrobble-store tags list --pool liked-only
scrobble-store tags list
scrobble-store playlist 'Night drive' --tag 'funk,soul' --exclude live --rank shuffle --per-artist 2
scrobble-store playlist 'New jazz' --tag jazz --rank newest --first-played-days 180 --save
```

Import runs prioritize frequently played music and checkpoint each community
lookup in `index/tags.sqlite` under the mirror. Repeat to fill in more of the
library. Successful lookups, including empty results, stay fresh for 30 days.
`--personal` also imports your own Last.fm assignments separately, using up to
1,000 personal tag names. The batch limit applies only to community lookups.
Use `--limit 0 --personal` for personal tags alone. Local edits live in
`tags/local.json` in the mirror and are never sent to Last.fm. If you version
your mirror, these edits can be included in commits. Reindexing preserves them.
The Tags tab flags local assignments that lose their corresponding library
entry after a rename or deletion.

## Publish on demand

After connecting Spotify, run a preview with `--dry-run`. Remove that flag to
create or refresh the playlist. Use `--save` to store the definition as well.

```sh
scrobble-store spotify mix 'Funk favorites' --tag funk --rank plays --per-artist 3 --dry-run
scrobble-store spotify saved 'New jazz' --dry-run
scrobble-store spotify saved --dry-run
```

The matcher checks normalized title and artist credits, keeping version names
such as Live and Remix. It prefers albums present in your history. Distinct
Spotify results with a shared recording code (ISRC) can match automatically.
For ambiguous results, use the app to choose a recording, paste a Spotify track
link, or skip the track. Save your choices to reuse them across mixes. Choose
**Automatic** and save to clear an override. Choices are keyed by exact Last.fm
artist and title, across albums. Unresolved tracks and duplicate URIs are
skipped, so a published mix may be shorter than its requested size.

Each name identifies one managed private playlist in the Spotify state directory.
Case and extra whitespace are ignored. Publishing again **replaces the contents**
of that playlist. A new name creates a separate playlist. Empty results leave
existing playlists intact. The original `spotify sync` playlist stays separate,
and its name is reserved.

Spotify can initially make an empty playlist public even when the app requests
a private one. Choose **Open playlist on Spotify**, select **Make private** in
its menu, then click **Publish to Spotify** again. Your recording choices are
preserved. The CLI prints a link for each playlist that needs this step.
`spotify saved` continues refreshing other mixes and exits with an error if
any playlists still need a privacy change. Rerun it to fill those playlists.

## Playlist settings

The app and CLI share `~/.config/scrobble-store/<username>/playlists.toml`.
Override the path with `SCROBBLE_PLAYLISTS_CONFIG`. The app rewrites this file
when saving or removing definitions. Keep aliases lowercase. Weights scale
community strengths by percentage before applying the threshold. Personal
tags bypass the strength filter. Set a source weight to zero to ignore it.

```toml
community_threshold = 10
artist_weight = 70
album_weight = 90
track_weight = 100

[aliases]
"hip-hop" = "hip hop"

[[playlists]]
name = "Night drive"
pool = "prefer_liked"
ranking = "shuffle"
include_any = ["funk", "soul"]
include_personal = ["driving"]
exclude = ["live"]
min_plays = 2
max_tracks_per_artist = 3
limit = 40

[[groups]]
min_tag_tracks = 30
max_playlists = 5
ignore = ["seen live"]

[groups.template]
name = "Latest {tag}"
pool = "liked_only"
ranking = "recent"
limit = 25
```

The `pool` setting accepts `scrobbles`, `liked_only` and `prefer_liked`.
For the original Rediscover mix, set `pool` in `spotify.toml` or override it
for one run with `spotify sync --pool liked-only`.

A track must match every `include_all` tag and none of the `exclude` tags.
If either optional list is set, the track must also match an `include_any`
tag or a personal tag in `include_personal`. Additional filters include
`min_strength`, `max_plays`, `first_played_days`, `last_played_days`, and
`min_gap_days`. Time windows are measured from the end of the mirrored history.
Rankings are `plays`, `recent`, `newest`, `deep_cuts` (CLI `deep-cuts`), `shuffle`,
and `rediscover`. Rediscover and positive minimum gaps require uninterrupted
sync coverage since the last play.

## Connect Spotify

1. In the [Spotify Developer Dashboard](https://developer.spotify.com/dashboard),
   create a Web API app and register `http://127.0.0.1:43821/callback` as a redirect
   URI. Copy its Client ID. The CLI uses PKCE and needs no client secret. Spotify
   requires Premium for the owner of a Development Mode app.
2. Create `~/.config/scrobble-store/spotify.toml` (or use `--config`). The values
   below show the default ranking and playlist size.

   ```toml
   client_id = "YOUR_CLIENT_ID"
   lastfm_username = "your-lastfm-username"
   playlist_name = "Forgotten Favorites"
   redirect_port = 43821
   limit = 50
   min_plays = 10
   min_gap_days = 1095
   gap_weight = 50
   ```

3. Run these commands using a `scrobble-store` binary from this checkout. If
   needed, build it with `nix build .#scrobble-store --out-link result-spotify`
   and use `./result-spotify/bin/scrobble-store`.

   ```sh
   scrobble-store spotify login
   scrobble-store spotify sync --dry-run
   scrobble-store spotify sync
   ```

   Spotify may create the new playlist with link access enabled. If sync reports
   that the playlist is public, open the link it prints, choose **Make private**
   in Spotify's playlist menu, and run the sync again. The command checks the
   playlist's reported visibility before writing tracks.

   Open the login URL in a browser on the same machine. With a headless host,
   forward the callback port first using `ssh -L 43821:127.0.0.1:43821 HOST`.
   On Spotify token expiry or revocation, run `spotify login` again with the
   same account. The saved playlist ID is retained.

The playlist name is used on creation. The limit can be 1–100. The gap weight
ranges from 0 (play count) through 50 (play count × time away) to 100 (time away).
Searches check the title and artist and skip unmatched candidates. The dry run
shows the actual Spotify matches and leaves playlists untouched.

The sync command reads a local Last.fm mirror. Run the playlist refresh on the
same host as the existing scrubber or sync job. For a mirror outside the usual
XDG data directory, pass `--data-dir` or set `SCROBBLE_STORE_DIR`.

The refresh token is encrypted for the current Linux user with `systemd-creds`.
Run the timer under the same user and machine as the login. The state and cache
default to `scrobble-store/spotify` under their respective XDG directories and
can be overridden with `--state-dir` and `--cache-dir`. The Liked Songs cache
is stored in `liked-songs-v1.json` under that cache directory. To share custom
locations with the app and local previews, set `SCROBBLE_SPOTIFY_STATE_DIR`
and `SCROBBLE_SPOTIFY_CACHE_DIR`.

## Refresh daily

For all saved mixes and groups, use `spotify saved` in the service below.
Use `spotify sync` for the original Rediscover playlist. To keep expanding
tag coverage, run `tags sync --limit 100` before refreshing, with the API key
and username available to that job.

Save these as `~/.config/systemd/user/scrobble-spotify.service` and
`~/.config/systemd/user/scrobble-spotify.timer`. Use the absolute path to the
installed binary and ensure `systemd-creds` is on the service's PATH.

```systemd
[Unit]
Description=Refresh the Spotify Forgotten Favorites playlist

[Service]
Type=oneshot
ExecStart=/absolute/path/to/scrobble-store spotify sync
```

```systemd
[Unit]
Description=Refresh Spotify Forgotten Favorites daily

[Timer]
OnCalendar=daily
Persistent=true

[Install]
WantedBy=timers.target
```

Enable it with `systemctl --user daemon-reload` followed by
`systemctl --user enable --now scrobble-spotify.timer`.
