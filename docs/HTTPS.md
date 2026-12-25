# nebula-server behind a reverse proxy (HTTPS)

nebula-server speaks plain HTTP. On your home network that's usually fine. To open it from outside, put a reverse proxy in front that adds HTTPS, or use a private network such as [Tailscale](https://tailscale.com), which needs neither a domain nor an open port.

> Don't forward port 5080 on your router directly to Nebula. Without HTTPS, the password and the session travel in the clear.

What Nebula needs from the proxy:

- WebSocket on `/api/v1/events` (without it the interface doesn't update by itself).
- `X-Forwarded-Proto: https`, so that the session cookie is marked as secure and the download links that Sonarr and Radarr get are `https` too.
- Request bodies of up to 100 MB, the size of a big `.nzb`.
- Its own host name (`nebula.example.com`). Nebula doesn't work under a path such as `example.com/nebula`.

If only the proxy should reach Nebula, start it with `--bind 127.0.0.1` (or don't publish the port in Docker, and put both containers in the same network).

## Caddy

```
nebula.example.com {
    reverse_proxy 127.0.0.1:5080
}
```

Caddy gets the certificate by itself and already does everything above.

## nginx

```nginx
server {
    listen 443 ssl;
    http2 on;
    server_name nebula.example.com;
    ssl_certificate     /etc/letsencrypt/live/nebula.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/nebula.example.com/privkey.pem;

    client_max_body_size 100m;

    location / {
        proxy_pass http://127.0.0.1:5080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 1h;
    }
}
```

In **Nginx Proxy Manager**, create a Proxy Host to the server's IP and port 5080, turn on **Websockets Support** and, in the SSL tab, **Force SSL**.

## Traefik (Docker labels)

```yaml
services:
  nebula:
    image: ghcr.io/comasss/nebula:latest
    labels:
      - traefik.enable=true
      - traefik.http.routers.nebula.rule=Host(`nebula.example.com`)
      - traefik.http.routers.nebula.entrypoints=websecure
      - traefik.http.routers.nebula.tls.certresolver=letsencrypt
      - traefik.http.services.nebula.loadbalancer.server.port=5080
```

## With another login in front (Authelia, Authentik…)

Leave these paths out of it, because the programs that use them can't go through a login page. They have their own keys:

- `/api`, `/sabnzbd/api` and `/newznab/api`: Sonarr, Radarr and Prowlarr, with the API key.
- `/health`: monitors.

## Inside a dashboard

Nebula only lets itself be shown inside a frame of its own address. To put it in a dashboard such as Organizr or Homarr, allow that address:

```bash
nebula-server --frame-ancestors "'self' https://panel.example.com"
# In Docker: -e "NEBULA_FRAME_ANCESTORS='self' https://panel.example.com"
```
