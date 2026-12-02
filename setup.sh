#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    printf 'Usage: %s https://inferic.example.com\n' "$0" >&2
    exit 2
fi

invalid_origin() {
    printf 'Enter an HTTPS origin with a hostname and optional port.\n' >&2
    exit 2
}

origin=${1%/}
case "$origin" in
    *[!A-Za-z0-9.:/-]*) invalid_origin ;;
esac
if ! printf '%s\n' "$origin" | LC_ALL=C grep -Exq 'https://[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?(:[0-9]{1,5})?'; then
    invalid_origin
fi
authority=$(printf '%s' "${origin#https://}" | LC_ALL=C tr '[:upper:]' '[:lower:]')
case "$authority" in
    *:*)
        port=${authority##*:}
        if [ "$port" -lt 1 ] || [ "$port" -gt 65535 ]; then
            invalid_origin
        fi
        host=${authority%:*}
        if [ "$port" -eq 443 ]; then
            authority=$host
        else
            authority="$host:$(expr "$port" + 0)"
        fi
        ;;
esac
origin="https://$authority"

cd "$(dirname "$0")"
if [ -e .env ] || [ -L .env ]; then
    printf 'Using the existing .env. Check INFERIC_ORIGIN there before starting the gateway.\n'
    exit 0
fi

config_key=$(openssl rand -base64 32)
dashboard_password=$(openssl rand -hex 32)
umask 077
set -C
printf '%s\n' \
    "INFERIC_ORIGIN=$origin" \
    "INFERIC_CONFIG_KEY=$config_key" \
    "INFERIC_DASHBOARD_KEY=$dashboard_password" \
    'INFERIC_PUBLIC_DASHBOARD=false' \
    'CLOUDFLARE_TUNNEL_TOKEN=' > .env

printf 'Created .env. The dashboard password is in INFERIC_DASHBOARD_KEY.\n'
