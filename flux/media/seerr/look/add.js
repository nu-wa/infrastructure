// Seerr has no setting for a stylesheet (github.com/seerr-team/seerr/issues/3643). Node loads this before
// Seerr (NODE_OPTIONS in helm-release.yaml); it adds ours to the <head> of every page that React renders.
// It changes no file, so it does not mind updates. Whatever goes wrong here, Seerr starts with its own look.
if (process.argv[1]?.endsWith("/dist/index.js")) {
  try {
    const { createHash } = require("node:crypto");
    const { readFileSync } = require("node:fs");
    const react = require("node:module").createRequire(process.argv[1])("react/jsx-runtime");
    const { jsx, jsxs } = react;
    // The checksum makes browsers fetch a changed file.
    const address = (name) => {
      const sum = createHash("sha256").update(readFileSync(`${__dirname}/${name}`)).digest("hex");
      return `/look/${name}?${sum.slice(0, 12)}`;
    };
    const look = [
      jsx("link", { rel: "stylesheet", href: address("seerr.css") }, "look"),
      jsx("script", { defer: true, src: address("glow.js") }, "glow"),
    ];
    react.jsxs = (type, props, key) =>
      type === "head" ? jsxs(type, { ...props, children: [props.children, look] }, key) : jsxs(type, props, key);
    console.log("theme: added to the pages");
  } catch (error) {
    console.log("theme: not added:", error.message);
  }
}
