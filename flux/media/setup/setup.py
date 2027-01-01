"""Connects the media apps to each other. Runs every 30 minutes after Recyclarr, and is safe to repeat.

It sets only what is listed here. Usenet logins, indexers and subtitle accounts are entered in the
apps, and stay as they are.
"""

import datetime
import json
import os
import socket
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

KEY = {
    name: os.environ[f"{name.upper()}_API_KEY"]
    for name in ("radarr", "sonarr", "prowlarr", "sabnzbd", "bazarr", "seerr")
}
RADARR = "http://radarr:7878"
SONARR = "http://sonarr:8989"
PROWLARR = "http://prowlarr:9696"
BAZARR = "http://bazarr:6767"
SEERR = os.environ.get("SEERR_URL", "http://media-seerr-seerr-chart")

FILMS = {"folder": "/data/movies", "profile": "4K HDR"}
SERIES = {"folder": "/data/tv", "profile": "1080p"}

# Subtitle sites that need no account. Used until providers are chosen in Bazarr.
SUBTITLE_SITES = ["soustitreseu", "yifysubtitles", "tvsubtitles"]


def request(method, url, headers, body=None, form=None):
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers = headers | {"Content-Type": "application/json"}
    elif form is not None:
        data = urllib.parse.urlencode(form).encode()
    call = urllib.request.Request(url, method=method, data=data, headers=headers)
    try:
        with urllib.request.urlopen(call, timeout=60) as answer:
            text = answer.read()
    except urllib.error.HTTPError as error:
        reason = error.read()[:500].decode(errors="replace")
        raise RuntimeError(f"{method} {url.split('?')[0]}: {error.code} {reason}") from None
    return json.loads(text) if text.strip() not in (b"", b"OK") else None


def api(app, base):
    header = {"X-Api-Key": KEY[app]}
    return lambda method, path, body=None, form=None: request(method, base + path, header, body, form)


def say(text):
    print(text, flush=True)


def put_changed(call, path, current, wanted, name):
    """Write settings only when one of them differs."""
    if all(current.get(key) == value for key, value in wanted.items()):
        return
    call("PUT", path, current | wanted)
    say(f"{name}: updated")


def named(call, path, schema_name, name, settings, fields):
    """Create or correct one entry (a download client or an app) by its name."""
    entry = next((item for item in call("GET", path) if item["name"] == name), None)
    created = entry is None
    if created:
        entry = next(s for s in call("GET", f"{path}/schema") if s["implementation"] == schema_name)
        entry.pop("presets", None)
    before = json.dumps(entry, sort_keys=True)
    entry |= settings | {"name": name}
    secret_changed = False
    for field in entry["fields"]:
        if field["name"] not in fields:
            continue
        # Keys are shown as asterisks, so whether one is right cannot be seen.
        if field.get("privacy") == "apiKey" and not created:
            secret_changed = True
        field["value"] = fields[field["name"]]
    if created:
        call("POST", path, entry)
        say(f"{name}: added")
    elif secret_changed or json.dumps(entry, sort_keys=True) != before:
        call("PUT", f"{path}/{entry['id']}", entry)


def folders():
    for path in (FILMS["folder"], SERIES["folder"], "/data/downloads/incomplete", "/data/downloads/complete"):
        os.makedirs(path, exist_ok=True)


def sabnzbd():
    # Its own name is refused until it is in host_whitelist, its address never is.
    base = f"http://{socket.gethostbyname('sabnzbd')}:8080/api"

    def call(**options):
        query = urllib.parse.urlencode(options | {"output": "json", "apikey": KEY["sabnzbd"]})
        return request("GET", f"{base}?{query}", {})

    wanted = {
        "download_dir": "/data/downloads/incomplete",
        "complete_dir": "/data/downloads/complete",
        "host_whitelist": ["sabnzbd", "sabnzbd.media.svc.cluster.local", "sabnzbd.kys.dog"],
    }
    current = call(mode="get_config", section="misc")["config"]["misc"]
    for key, value in wanted.items():
        if isinstance(value, list):
            if set(value) <= set(current[key]):
                continue
            value = ",".join(sorted(set(current[key]) | set(value)))
        elif current[key] == value:
            continue
        answer = call(mode="set_config", section="misc", keyword=key, value=value)
        if answer.get("status") is False:
            raise RuntimeError(f"SABnzbd refused {key}: {answer.get('error')}")
        say(f"SABnzbd: {key} set")
    categories = {c["name"]: c for c in call(mode="get_config", section="categories")["config"].get("categories", [])}
    for name in ("movies", "tv"):
        if categories.get(name, {}).get("dir") != name:
            call(mode="set_config", section="categories", keyword=name, name=name, dir=name)
            say(f"SABnzbd: category {name} set")


def arr(app, base, folder, category_field):
    call = api(app, f"{base}/api/v3")
    if folder not in [item["path"].rstrip("/") for item in call("GET", "/rootfolder")]:
        call("POST", "/rootfolder", {"path": folder})
        say(f"{app}: folder {folder} added")
    media = call("GET", "/config/mediamanagement")
    put_changed(
        call,
        "/config/mediamanagement",
        media,
        {"importExtraFiles": True, "extraFileExtensions": "srt,ass"},
        f"{app} media management",
    )
    # A release marked MULTi holds the original language too, which its name does not say.
    for indexer in call("GET", "/indexer"):
        field = next((f for f in indexer["fields"] if f["name"] == "multiLanguages"), None)
        if field is not None and field.get("value") != [-2]:
            field["value"] = [-2]
            call("PUT", f"/indexer/{indexer['id']}?forceSave=true", indexer)
            say(f"{app}: indexer {indexer['name']} now knows MULTi")
    category = os.path.basename(folder)
    named(
        call,
        "/downloadclient",
        "Sabnzbd",
        "SABnzbd",
        {"enable": True},
        {"host": "sabnzbd", "port": 8080, "apiKey": KEY["sabnzbd"], category_field: category},
    )


# Lower is tried first (1 to 50). Radarr and Sonarr pick the higher priority when the same release
# is on both indexers, so the one with the small daily download limit is only used when it is the
# only one that has it. Prowlarr passes the priority on to both apps. Other indexers stay as they are.
INDEXER_PRIORITY = {"nzbgeek": 10, "drunkenslug": 40}


def indexer_priorities(call):
    for indexer in call("GET", "/indexer"):
        wanted = INDEXER_PRIORITY.get(indexer["name"].lower())
        if wanted is not None and indexer.get("priority") != wanted:
            call("PUT", f"/indexer/{indexer['id']}?forceSave=true", indexer | {"priority": wanted})
            say(f"Prowlarr: {indexer['name']} priority is now {wanted}")


def prowlarr():
    call = api("prowlarr", f"{PROWLARR}/api/v1")
    indexer_priorities(call)
    for app, base in (("radarr", RADARR), ("sonarr", SONARR)):
        named(
            call,
            "/applications",
            app.title(),
            app.title(),
            {"syncLevel": "fullSync"},
            {"prowlarrUrl": PROWLARR, "baseUrl": base, "apiKey": KEY[app]},
        )


def bazarr():
    call = api("bazarr", BAZARR + "/api")
    name = "French, else English"
    profiles = call("GET", "/system/languages/profiles")
    profile = next((item for item in profiles if item["name"] == name), None)
    form = []
    if profile is None:
        number = max([item["profileId"] for item in profiles], default=0) + 1
        items = [
            {"id": i, "language": code, "audio_exclude": "False", "audio_only_include": "False",
             "hi": "False", "forced": "False"}
            for i, code in enumerate(("fr", "en"), 1)
        ]
        # The cutoff ends the search: with French found, English is not needed any more.
        profile = {"profileId": number, "name": name, "cutoff": 1, "items": items, "mustContain": [],
                   "mustNotContain": [], "originalFormat": None, "tag": None}
        enabled = {item["code2"] for item in call("GET", "/system/languages") if item["enabled"]}
        form += [("languages-enabled", code) for code in sorted(enabled | {"fr", "en"})]
        form += [("languages-profiles", json.dumps(profiles + [profile]))]

    wanted = {
        "general": {
            "use_sonarr": True, "use_radarr": True,
            "serie_default_enabled": True, "serie_default_profile": profile["profileId"],
            "movie_default_enabled": True, "movie_default_profile": profile["profileId"],
            # Picture subtitles make Jellyfin convert the film. Text ones are fetched instead.
            "use_embedded_subs": True, "ignore_pgs_subs": True, "ignore_vobsub_subs": True,
            # How often the missing ones are searched for again, in hours. Bazarr only takes 6, 12,
            # 24, 168 or 876000, so 6 (the fastest) it is.
            "wanted_search_frequency": 6, "wanted_search_frequency_movie": 6,
        },
        # How often new series, episodes and films are picked up from the apps, in minutes.
        "sonarr": {"ip": "sonarr", "port": 8989, "apikey": KEY["sonarr"], "series_sync": 5, "episodes_sync": 5},
        "radarr": {"ip": "radarr", "port": 7878, "apikey": KEY["radarr"], "movies_sync": 5},
    }
    settings = call("GET", "/system/settings")
    for section, values in wanted.items():
        for key, value in values.items():
            # A setting this version of Bazarr does not have is left out: the others still apply.
            if key not in settings[section]:
                say(f"Bazarr: no setting {section}.{key} in this version, skipped")
                continue
            if str(settings[section][key]) != str(value):
                form.append((f"settings-{section}-{key}", str(value).lower() if isinstance(value, bool) else value))
    if not settings["general"]["enabled_providers"]:
        form += [("settings-general-enabled_providers", site) for site in SUBTITLE_SITES]
    if form:
        call("POST", "/system/settings", form=form)
        say("Bazarr: updated")


# The default profile only applies to series and films Bazarr learns about from now on. Those it
# already has without a profile never get subtitles, so they get the French one, and the search for
# missing subtitles runs at once instead of at its next hour.
def bazarr_profiles():
    call = api("bazarr", BAZARR + "/api")
    profile = next((p for p in call("GET", "/system/languages/profiles") if p["name"] == "French, else English"), None)
    if profile is None:
        return
    changed = False
    for path, id_key, form_key, task in (
        ("series", "sonarrSeriesId", "seriesid", "wanted_search_missing_subtitles_series"),
        ("movies", "radarrId", "radarrid", "wanted_search_missing_subtitles_movies"),
    ):
        items = call("GET", f"/{path}?start=0&length=-1")["data"]
        form = []
        for item in items:
            if item.get("profileId") is None:
                form += [(form_key, item[id_key]), ("profileid", profile["profileId"])]
        if form:
            call("POST", f"/{path}", form=form)
            call("POST", "/system/tasks", form=[("taskid", task)])
            say(f"Bazarr: {len(form) // 2} {path} now have the French profile")
            changed = True
    return changed


def seerr():
    call = api("seerr", SEERR + "/api/v1")
    for app, base, choice in (("radarr", RADARR, FILMS), ("sonarr", SONARR, SERIES)):
        profiles = api(app, f"{base}/api/v3")("GET", "/qualityprofile")
        profile = next(item for item in profiles if item["name"] == choice["profile"])
        servers = call("GET", f"/settings/{app}")
        server = next((item for item in servers if item["isDefault"] and not item["is4k"]), None)
        host = urllib.parse.urlsplit(base)
        wanted = {
            "hostname": host.hostname, "port": host.port, "useSsl": False, "apiKey": KEY[app],
            "activeProfileId": profile["id"], "activeProfileName": profile["name"],
            "activeDirectory": choice["folder"],
        }
        if server is None:
            extra = {"minimumAvailability": "released"} if app == "radarr" else {"enableSeasonFolders": True}
            call("POST", f"/settings/{app}", {"name": app, "is4k": False, "isDefault": True} | extra | wanted)
            say(f"Seerr: {app} added")
        elif any(server.get(key) != value for key, value in wanted.items()):
            body = {key: value for key, value in (server | wanted).items() if key != "id"}
            call("PUT", f"/settings/{app}/{server['id']}", body)
            say(f"Seerr: {app} updated")


# Recyclarr can only use the formats of trash-guides, which has none that just says "this is HEVC".
HEVC = {
    "name": "HEVC",
    "includeCustomFormatWhenRenaming": False,
    "specifications": [{
        "name": "x265 or HEVC", "implementation": "ReleaseTitleSpecification", "negate": False, "required": True,
        "fields": [{"name": "value", "value": r"\b(x265|h[ ._-]?265|hevc)\b"}],
    }],
}
PROFILES = ("4K HDR", "4K", "1080p", "Anime")
# More than any release group is worth, so HEVC wins within a quality.
HEVC_SCORE = 3000


def prefer_hevc(app, base):
    call = api(app, f"{base}/api/v3")
    formats = {item["name"]: item["id"] for item in call("GET", "/customformat")}
    if "HEVC" not in formats:
        formats["HEVC"] = call("POST", "/customformat", HEVC)["id"]
        say(f"{app}: HEVC format added")
    for profile in call("GET", "/qualityprofile"):
        if profile["name"] not in PROFILES:
            continue
        item = next(item for item in profile["formatItems"] if item["format"] == formats["HEVC"])
        if item["score"] != HEVC_SCORE:
            item["score"] = HEVC_SCORE
            call("PUT", f"/qualityprofile/{profile['id']}", profile)
            say(f"{app}: {profile['name']} now prefers HEVC")


# Requests made while no indexer worked were searched once, found nothing, and are never searched
# again (the RSS feed only shows new releases). The ones that are still missing get a search, but
# none twice in a day and only a few per run, so the indexers' daily limits stay safe. The ones
# searched longest ago go first.
SEARCHES_PER_RUN = 15
SEARCH_AGAIN_AFTER = 24 * 3600


def searched_lately(item):
    when = item.get("lastSearchTime")
    if not when:
        return False
    try:
        then = datetime.datetime.fromisoformat(when.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return False
    return time.time() - then < SEARCH_AGAIN_AFTER


def search_missing(app, base, command, ids_key, skip):
    call = api(app, f"{base}/api/v3")
    page = call("GET", "/wanted/missing?page=1&pageSize=250&monitored=true")
    missing = [item for item in page.get("records", []) if not skip(item) and not searched_lately(item)]
    missing.sort(key=lambda item: item.get("lastSearchTime") or "")
    chosen = [item["id"] for item in missing[:SEARCHES_PER_RUN]]
    if chosen:
        call("POST", "/command", {"name": command, ids_key: chosen})
    say(f"{app}: searching {len(chosen)} of {len(missing)} missing")


# Radarr and Sonarr refuse to import a finished download they matched to the film or series only by
# the ID of the search that fetched it (the release title differs from the library title, for
# example a missing year). Files we asked for are safe to import, so this does what "Manual
# Import" in the queue does: it repeats the import with what the search already decided. Only
# files with a film or episodes and no rejection are imported. The rest stay in the queue.
def import_blocked(app, base, owner, ids):
    call = api(app, f"{base}/api/v3")
    queue = call("GET", "/queue?page=1&pageSize=200&includeUnknownMovieItems=false").get("records", [])
    blocked = {
        item["downloadId"]
        for item in queue
        if item.get("trackedDownloadState") == "importBlocked" and item.get("downloadId")
        and any("by ID" in text for note in item.get("statusMessages", []) for text in note.get("messages", []))
    }
    for download in sorted(blocked):
        quoted = urllib.parse.quote(download)
        files = []
        for entry in call("GET", f"/manualimport?downloadId={quoted}&downloadIds={quoted}&filterExistingFiles=true"):
            target = entry.get(owner)
            found = [target["id"]] if owner == "movie" and target else [e["id"] for e in entry.get("episodes") or []]
            if not found or entry.get("rejections"):
                say(f"{app}: {entry.get('path', '?').rsplit('/', 1)[-1]} left in the queue")
                continue
            files.append({
                "path": entry["path"], ids: found[0] if owner == "movie" else found,
                "quality": entry["quality"], "languages": entry.get("languages", []),
                "releaseGroup": entry.get("releaseGroup"), "downloadId": download,
            } | ({} if owner == "movie" else {"seriesId": target["id"]}))
        if files:
            call("POST", "/command", {"name": "ManualImport", "importMode": "auto", "files": files})
            say(f"{app}: importing {len(files)} file(s) the search had matched by ID")


def main():
    if sys.argv[1:] == ["import"]:
        steps = {
            "Radarr imports": lambda: import_blocked("radarr", RADARR, "movie", "movieId"),
            "Sonarr imports": lambda: import_blocked("sonarr", SONARR, "series", "episodeIds"),
        }
        return run(steps)
    run({
        "folders": folders,
        "SABnzbd": sabnzbd,
        "Radarr": lambda: arr("radarr", RADARR, FILMS["folder"], "movieCategory"),
        "Sonarr": lambda: arr("sonarr", SONARR, SERIES["folder"], "tvCategory"),
        "HEVC": lambda: [prefer_hevc("radarr", RADARR), prefer_hevc("sonarr", SONARR)],
        "Prowlarr": prowlarr,
        "Bazarr": bazarr,
        "Bazarr profiles": bazarr_profiles,
        "Seerr": seerr,
        # Last: the indexers are set up by then, and a failed search must not stop the steps above.
        "Missing films": lambda: search_missing(
            "radarr", RADARR, "MoviesSearch", "movieIds", lambda movie: movie.get("isAvailable") is False),
        "Missing episodes": lambda: search_missing(
            "sonarr", SONARR, "EpisodeSearch", "episodeIds", lambda episode: False),
    })


def run(steps):
    failed = []
    for name, step in steps.items():
        # An app may be restarting. The others are still set up when one stays away.
        for attempt in range(3):
            try:
                step()
                say(f"{name}: ok")
                break
            except Exception as error:  # noqa: BLE001
                reason = f"{type(error).__name__}: {error}"
                for key in KEY.values():
                    reason = reason.replace(key, "<key>")
                if attempt == 2:
                    say(f"{name}: FAILED, {reason}")
                    failed.append(name)
                else:
                    time.sleep(5)
    if failed:
        sys.exit(f"not set up: {', '.join(failed)}")


if __name__ == "__main__":
    main()
