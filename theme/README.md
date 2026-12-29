# Theme

The look of ksbh for the other apps: its warm dark and light colours and amber, its fonts, and its night sky.

- `tokens.css`, `fonts.css`, `sky.css`: shared by every app
- `light.css`: the light colours, for the apps that follow the system (Authentik, Forgejo, Sonarr, Radarr,
  Prowlarr, Bazarr, SABnzbd); the others are built dark only and stay dark
- `glow.js`: the light that follows the mouse, for apps that can load a script
- `apps/<app>.css`: what one app adds; its first comment says where the result goes
- `build.py`: puts it together (`theme/build.py`), and checks it (`theme/build.py --check`)

Change files here, never the results. The city and stars are drawn from the numbers in ksbh's `city.js`.
Fonts: Newsreader, Readex Pro and Spline Sans Mono, SIL Open Font License (`fonts/*-OFL.txt`).
