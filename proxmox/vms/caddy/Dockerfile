ARG CADDY_VERSION
FROM caddy:${CADDY_VERSION}-builder AS builder
ARG CADDY_VERSION
ARG OVH_PLUGIN_REF
ARG LAYER4_PLUGIN_REF
# The official builder image sets CADDY_VERSION=vX.Y.Z itself, which overrides this build
# argument, so strip any leading "v" before adding one.
RUN xcaddy build "v${CADDY_VERSION#v}" \
    --with "github.com/caddy-dns/ovh@${OVH_PLUGIN_REF}" \
    --with "github.com/mholt/caddy-l4@${LAYER4_PLUGIN_REF}"

FROM caddy:${CADDY_VERSION}-alpine
COPY --from=builder /usr/bin/caddy /usr/bin/caddy
