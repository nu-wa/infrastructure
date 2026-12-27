"""Connects the media apps to each other. Runs every night after Recyclarr, and is safe to repeat.

It sets only what is listed here. Usenet logins, indexers and subtitle accounts are entered in the
apps, and stay as they are.
"""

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
TDARR = os.environ.get("TDARR_URL", "http://tdarr:8266")
# Where Tdarr writes the new file: on the same share, so nothing fills a node's disk.
TDARR_CACHE = "/data/tdarr-cache"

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
    # Tdarr answers "OK" in plain text to some calls.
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
    for path in (FILMS["folder"], SERIES["folder"], "/data/downloads/incomplete", "/data/downloads/complete", TDARR_CACHE):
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


def prowlarr():
    call = api("prowlarr", f"{PROWLARR}/api/v1")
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
        },
        "sonarr": {"ip": "sonarr", "port": 8989, "apikey": KEY["sonarr"]},
        "radarr": {"ip": "radarr", "port": 7878, "apikey": KEY["radarr"]},
    }
    settings = call("GET", "/system/settings")
    for section, values in wanted.items():
        for key, value in values.items():
            if str(settings[section][key]) != str(value):
                form.append((f"settings-{section}-{key}", str(value).lower() if isinstance(value, bool) else value))
    if not settings["general"]["enabled_providers"]:
        form += [("settings-general-enabled_providers", site) for site in SUBTITLE_SITES]
    if form:
        call("POST", "/system/settings", form=form)
        say("Bazarr: updated")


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
PROFILES = ("4K HDR", "4K", "1080p")
# More than any release group is worth, so HEVC wins within a quality. H.264 is still taken when it
# is all there is, and Tdarr converts it.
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


def tdarr_library(name, folder, cache):
    """The settings of one Tdarr library: watch the folder, and put each file through our one rule."""
    days = ("Sun", "Mon", "Tue", "Wed", "Thur", "Fri", "Sat")
    return {
        "name": name, "folder": folder, "cache": cache, "output": "", "priority": 0,
        "foldersToIgnore": "", "foldersToIgnoreCaseInsensitive": False,
        "folderToFolderConversion": False, "folderToFolderConversionDeleteSource": False,
        "folderToFolderRecordHistory": True, "copyIfConditionsMet": False,
        "container": ".mkv", "containerFilter": "mkv,mp4,mov,m4v,mpg,mpeg,avi,webm,wmv,m2ts,ts",
        # The share sends no change notifications, so the folder is looked through every hour.
        "folderWatching": True, "useFsEvents": False, "folderWatchScanInterval": 3600,
        "scheduledScanFindNew": True, "scanOnStart": True, "scannerThreadCount": 1,
        "processLibrary": True, "processTranscodes": True, "processHealthChecks": False,
        "exifToolScan": True, "mediaInfoScan": True, "closedCaptionScan": False, "isDirectoryLibrary": False,
        "handbrake": False, "ffmpeg": True, "handbrakescan": True, "ffmpegscan": False, "preset": "",
        "pluginCommunity": False,
        "pluginIDs": [{"_id": "plugin1", "id": "Tdarr_Plugin_home_hevc_surround", "checked": True,
                       "source": "Local", "priority": 0, "InputsDB": {}}],
        "decisionMaker": {
            "settingsPlugin": True, "settingsFlows": False, "settingsVideo": False, "settingsAudio": False,
            "videoExcludeSwitch": True, "video_codec_names_exclude": [], "video_size_range_include": {"min": 0, "max": 100000},
            "video_height_range_include": {"min": 0, "max": 5000}, "video_width_range_include": {"min": 0, "max": 9000},
            "audioExcludeSwitch": True, "audio_codec_names_exclude": [], "audio_size_range_include": {"min": 0, "max": 100000},
        },
        "schedule": [{"_id": f"{day}:{hour:02}-{(hour + 1) % 24:02}", "checked": True} for day in days for hour in range(24)],
    }


def tdarr():
    def db(mode, collection, **more):
        return request("POST", TDARR + "/api/v2/cruddb", {}, {"data": {"collection": collection, "mode": mode} | more})

    # Without this a converted file waits for someone to accept it, and the original stays.
    general = db("getById", "SettingsGlobalJSONDB", docID="globalsettings")
    if not general.get("autoAcceptTranscodes"):
        db("update", "SettingsGlobalJSONDB", docID="globalsettings", obj={"autoAcceptTranscodes": True})
        say("Tdarr: converted files now replace the originals by themselves")
    existing = {library["_id"]: library for library in db("getAll", "LibrarySettingsJSONDB")}
    for key, name, folder in (("films", "Films", FILMS["folder"]), ("series", "Series", SERIES["folder"])):
        wanted = tdarr_library(name, folder, TDARR_CACHE)
        current = existing.get(key)
        if current is None:
            db("insert", "LibrarySettingsJSONDB", docID=key, obj=wanted | {"_id": key, "createdAt": int(time.time() * 1000)})
            # A new library is looked through at once.
            request("POST", TDARR + "/api/v2/scan-files", {},
                    {"data": {"scanConfig": {"dbID": key, "arrayOrPath": folder, "mode": "scanFindNew"}}})
            say(f"Tdarr: library {name} added")
        elif any(current.get(setting) != value for setting, value in wanted.items()):
            db("update", "LibrarySettingsJSONDB", docID=key, obj=wanted)
            say(f"Tdarr: library {name} updated")


def main():
    failed = []
    steps = {
        "folders": folders,
        "SABnzbd": sabnzbd,
        "Radarr": lambda: arr("radarr", RADARR, FILMS["folder"], "movieCategory"),
        "Sonarr": lambda: arr("sonarr", SONARR, SERIES["folder"], "tvCategory"),
        "HEVC": lambda: [prefer_hevc("radarr", RADARR), prefer_hevc("sonarr", SONARR)],
        "Prowlarr": prowlarr,
        "Bazarr": bazarr,
        "Seerr": seerr,
        "Tdarr": tdarr,
    }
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
