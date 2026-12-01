#!/usr/bin/env bash
# Deployment hook template. garmin-mcp does not ship a deployment.
#
# Copy this file to deploy.sh (git ignores it) and put your own steps there:
#   cp deploy.example.sh deploy.sh && chmod +x deploy.sh
#
# A typical deployment builds a static Linux binary, copies it to the server,
# installs it over /usr/local/bin/garmin-mcp and restarts the service. See
# DEPLOY.md for the build, the systemd unit and the authenticating proxy.
#
#   scripts/build-release.sh
#   scp dist/garmin-mcp user@server:
#   ssh user@server 'sudo install -m 0755 garmin-mcp /usr/local/bin/garmin-mcp && sudo systemctl restart garmin-mcp'
set -euo pipefail

echo "deploy.sh is not configured. Copy deploy.example.sh to deploy.sh and add your own deploy steps." >&2
exit 1
