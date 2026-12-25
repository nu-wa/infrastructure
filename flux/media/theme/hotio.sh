#!/bin/sh
# Links the look from theme/ in the app's own pages, before the app starts. The edit is gone with the
# container, and made again in the next one. Runs in Sonarr, Radarr, Prowlarr, Bazarr and SABnzbd.
#
# hotio's images do not start the app when a script here fails, so this one always ends well: the app
# then has its own look, and the log has a line that starts with "theme:".

# copy <file> <folder>: prints the name of the copy, with a checksum so that browsers fetch a changed one.
copy() {
  name="theme-$(sha256sum "$1" | cut -c1-12).${1##*.}"
  cp "$1" "$2/$name" && chmod 644 "$2/$name" && echo "$name"
}

# link <folder the app serves> <address of that folder> <page>...
link() {
  if ! style=$(copy /theme/style.css "$1") || ! glow=$(copy /theme/glow.js "$1"); then
    echo "theme: cannot copy the files to $1"
    return
  fi
  # shellcheck disable=SC2059 # the address has the %s
  tags="<link rel=\"stylesheet\" href=\"$(printf "$2" "$style")\"><script defer src=\"$(printf "$2" "$glow")\"></script>"
  shift 2
  for page; do
    # First what an earlier start of the same container added.
    sed -i -e 's|<link [^>]*theme-[0-9a-f]\{12\}\.css[^>]*><script [^>]*theme-[0-9a-f]\{12\}\.js[^>]*></script>||' \
      -e "s|</head>|$tags&|" "$page"
    if grep -qs "$style" "$page"; then
      echo "theme: added to $page"
    else
      echo "theme: $page cannot be changed, or is not what it was"
    fi
  done
}

if [ -d /app/bin/UI ]; then
  link /app/bin/UI/Content '/Content/%s' /app/bin/UI/index.html
elif [ -d /app/bin/frontend/build ]; then
  link /app/bin/frontend/build/assets './assets/%s' /app/bin/frontend/build/index.html
elif [ -d /app/interfaces/Glitter ]; then
  # Cheetah templates: $url puts the address of the app in front.
  cd /app/interfaces && link Config/templates/staticcfg/css "\$url('staticcfg/css/%s')" \
    Glitter/templates/main.tmpl Config/templates/_inc_header_uc.tmpl Config/templates/login/main.tmpl wizard/inc_top.tmpl
else
  echo "theme: no page known to this script"
fi
exit 0
