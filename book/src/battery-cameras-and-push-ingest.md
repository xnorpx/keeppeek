# Battery cameras and push ingest

Battery- and solar-powered IP cameras (such as Reolink Argus models) sleep most of the time to save battery. A 24/7 video connection keeps their radio and encoder awake and drains the battery fast.

KeepPeek pairs **push ingest** (`[camera_ingest]`) with **sleep-when-idle ("Peek") mode**. You receive motion events, snapshots, and recorded clips without keeping the camera awake:

- With `sleep_when_idle = true`, KeepPeek leaves the camera asleep while no viewer watches live video and no wake lease is active. KeepPeek reports canonical health `state` as `stopped` with `reason` `battery_sleeping`.
- When PIR motion wakes the camera, it pushes a snapshot, MP4 clip, or email alert to KeepPeek's local FTP or SMTP listener, then sleeps again.
- When you open live view, KeepPeek wakes the camera on demand and disconnects after you leave.

```mermaid
flowchart LR
    S["Sleeping camera (stopped / battery_sleeping)"] -->|"PIR motion"| M["Camera wakes briefly"]
    M -->|"FTP 2121 or SMTP 2525"| I["KeepPeek local ingest"]
    I -->|"Store clip, JPEG, event"| C["Catalog and dashboard tile"]
    M -->|"Upload done"| S
    V["Operator opens live view"] -->|"BCUDP or battery_wake"| W["On-demand live stream"]
    W -->|"Viewer leaves"| S
```

## Choosing Option 1 (FTP), Option 2 (SMTP), or both

You can enable FTP, SMTP, or both in `config.toml`. Assign `protocols = ["ftp"]`, `["smtp"]`, or `["ftp", "smtp"]` per camera:

| Option                   | How it works                                                                                                                   | Power impact             | Best for                                                                                  |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------ | ------------------------ | ----------------------------------------------------------------------------------------- |
| **Option 1: Local FTP**  | Camera uploads JPEG snapshots and MP4 motion clips to KeepPeek's local FTP listener (`2121` plus passive `2122–2150`).         | Lowest extra power draw  | Capturing thumbnails and recorded clips while the camera is already awake for motion.     |
| **Option 2: Local SMTP** | Camera sends an email alert to KeepPeek's local SMTP listener (`2525`) with optional attached JPEG snapshots and subject cues. | Low (or medium on wake)  | Lightweight motion/AI alerts without FTP, or pairing with FTP for faster text-based cues. |
| **Both FTP + SMTP**      | Enables both listeners so each camera can use FTP for clips/snapshots, SMTP for email alerts, or both independently.           | Depends on per-cam setup | Mixed camera fleets or using FTP for full MP4 clips while testing SMTP alerts.            |

### How SMTP fallback options work

- **`smtp_wake_snapshot = true`** (default): If an email alert arrives without a JPEG attachment, KeepPeek opens one short Baichuan session (`10 s` budget) to capture a snapshot thumbnail and disconnects. If the email carries a JPEG attachment, KeepPeek skips the wake-up capture.
- **`smtp_wake_record_secs`** (`0` by default, max `300`): Wakes the live Baichuan worker for the configured seconds on an email alert to record extra footage. Leave this at `0` if FTP uploads MP4 clips.

## Ports and firewall rules

Unlike outgoing pulls from KeepPeek to a camera, **FTP and SMTP push require the camera to open incoming TCP connections to your KeepPeek host**. Allow these LAN connections in your OS firewall (Windows Defender Firewall, `ufw`, `firewalld`, macOS Application Firewall) and in any VLAN/subnet ACLs.

| Port / Protocol             | Purpose                                            | Direction         | Default in `config.toml`                             | Required when                              |
| --------------------------- | -------------------------------------------------- | ----------------- | ---------------------------------------------------- | ------------------------------------------ |
| **TCP `2121`**              | Local FTP control channel                          | Camera → KeepPeek | `camera_ingest.ftp.bind = "0.0.0.0:2121"`            | `camera_ingest.ftp.enabled = true`         |
| **TCP `2122–2150`**         | Local FTP passive (`PASV`/`EPSV`) data             | Camera → KeepPeek | `passive_port_min = 2122`, `passive_port_max = 2150` | `camera_ingest.ftp.enabled = true`         |
| **TCP `2525`**              | Local SMTP email alert listener                    | Camera → KeepPeek | `camera_ingest.smtp.bind = "0.0.0.0:2525"`           | `camera_ingest.smtp.enabled = true`        |
| **UDP ephemeral (inbound)** | Reolink BCUDP discovery return packets (`D2C_C_R`) | Camera → KeepPeek | OS-assigned UDP socket on `keeppeek` binary          | Reolink cameras with `transport = "udp"`   |
| **UDP `9999` & `58200`**    | Local `[battery_wake]` P2P wake middleman          | Camera ↔ KeepPeek | `middleman_port = 9999`, `register_port = 58200`     | `[battery_wake].enabled = true` (optional) |

### Host firewall checklist

- **Why battery cameras fail while wired cameras work:** Wired RTSP and Baichuan TCP cameras use outgoing connections from KeepPeek. Battery cameras (such as Reolink Argus) require inbound TCP for FTP (`2121`, `2122–2150`) and SMTP (`2525`). They also require inbound UDP on ephemeral ports for BCUDP replies (`D2C_C_R`) when `transport = "udp"`, plus UDP `9999` and `58200` when you enable `[battery_wake]`.
- **Routed VLANs and multi-subnet LANs:** Do not restrict firewall rules to the local subnet (`LocalSubnet` on Windows) when cameras sit on another routed subnet or VLAN. For example, a host on `192.168.137.0/24` and an Argus Solar on `192.168.6.0/24` need explicit CIDRs in both the host firewall and router/VLAN ACLs.
- **Multi-NIC, Docker, VLAN, and NAT hosts (`public_ip`):** During FTP `PASV`, KeepPeek tells the camera which IPv4 address to connect to for data. By default, KeepPeek reads the local IPv4 address from the accepted control socket. Behind Docker port publishing or NAT, set `camera_ingest.ftp.public_ip = "<KEEPPEEK_LAN_IPV4>"` to the address the camera can route to.
- **Same-host port collision:** Unprivileged ports `2121` and `2525` avoid root or `CAP_NET_BIND_SERVICE` requirements on Linux and macOS and avoid conflicts with system daemons. Do not include `2121` or `2525` in `passive_port_min..=passive_port_max`.

### Windows Defender Firewall (including supervised upgrades and routed VLANs)

Four Windows Defender Firewall behaviors affect battery cameras while wired TCP cameras keep working:

- **Auto-created `Block` rules override `Allow` rules:** Windows can auto-create `Inbound` **`Block`** rules for `keeppeek.exe` when it listens in the background without an accepted prompt or uses the **Public** profile. An explicit `Block` rule overrides every `Allow` rule, including port-based rules for `2121`, `2122–2150`, and `2525`. Delete the executable `Block` rule before testing inbound traffic.
- **Supervised versioned binary paths:** `keeppeek-supervisor` runs each version from `<config_dir>\supervisor\versions\<slot_id>\keeppeek.exe`. This lives under `%APPDATA%\keeppeek\...` for interactive logins, or `C:\Windows\System32\config\systemprofile\AppData\Roaming\keeppeek\...` under `LocalSystem`. Every upgrade or staged build runs from a new path, so Windows treats it as a new app and can auto-block inbound traffic again.
- **Routed VLANs and multi-subnet LANs:** Do not use `-RemoteAddress LocalSubnet` when cameras sit on a different routed subnet or VLAN. Scope `-RemoteAddress` to your camera/LAN CIDRs, or `Any` on an isolated firewalled LAN.
- **Quick symptom check:** Watch for stopped FTP/SMTP uploads or `BCUDP discovery timed out` wake failures right after an install or upgrade while wired TCP cameras stay healthy. Inspect firewall rules for the active `keeppeek.exe` path.

Run these commands in an **Administrator** PowerShell prompt to inspect current rules:

```powershell
# 1. Inspect network profiles, Private NotifyOnListen setting, and KeepPeek rules (read-only)
Get-NetConnectionProfile | Format-Table Name,InterfaceAlias,NetworkCategory -AutoSize
Get-NetFirewallProfile -Profile Private | Format-Table Name,Enabled,NotifyOnListen -AutoSize
Get-NetFirewallApplicationFilter |
  Where-Object { $_.Program -like "*keeppeek*" } |
  ForEach-Object {
    $rule = Get-NetFirewallRule -AssociatedNetFirewallApplicationFilter $_
    [PSCustomObject]@{
      Program     = $_.Program
      DisplayName = $rule.DisplayName
      Direction   = $rule.Direction
      Action      = $rule.Action
      Profile     = $rule.Profile
      Enabled     = $rule.Enabled
    }
  } | Format-Table -AutoSize
```

#### Recommended permanent (upgrade-safe) setup

These version-independent (`Program: Any`) rules survive `keeppeek-supervisor` updates without per-version firewall edits:

```powershell
# 1. Ensure your LAN/camera NIC uses the Private Windows network profile
Set-NetConnectionProfile -InterfaceAlias "Ethernet" -NetworkCategory Private

# 2. Stop Windows from silently auto-creating per-executable Block rules on Private
Set-NetFirewallProfile -Profile Private -NotifyOnListen False

# 3. Remove any previously auto-created Inbound Block rules for KeepPeek binaries
Get-NetFirewallApplicationFilter |
  Where-Object { $_.Program -like "*keeppeek*" } |
  ForEach-Object { Get-NetFirewallRule -AssociatedNetFirewallApplicationFilter $_ } |
  Where-Object { $_.Direction -eq "Inbound" -and $_.Action -eq "Block" } |
  Remove-NetFirewallRule

# 4. Create permanent version-independent (Program: Any) Allow rules scoped to your camera subnet
# Replace 192.168.6.0/24 (or specific camera IPs) with your camera LAN/VLAN CIDR.
New-NetFirewallRule -DisplayName "KeepPeek Camera Ingest (TCP)" `
  -Direction Inbound -Protocol TCP -LocalPort 2121,2122-2150,2525 `
  -RemoteAddress 192.168.6.0/24 -Profile Private -Action Allow -Enabled True

New-NetFirewallRule -DisplayName "KeepPeek Argus BCUDP (UDP)" `
  -Direction Inbound -Protocol UDP `
  -RemoteAddress 192.168.6.0/24 -Profile Private -Action Allow -Enabled True

# Optional: if accessing the KeepPeek Web UI from another device on the LAN (not only 127.0.0.1),
# add Program: Any rules for TCP 8081 (HTTP) and inbound UDP (ephemeral ports bound by WebRTC
# sessions in src/webrtc.rs) scoped to your viewing LAN CIDR(s):
# New-NetFirewallRule -DisplayName "KeepPeek Web UI (TCP)" `
#   -Direction Inbound -Protocol TCP -LocalPort 8081 `
#   -RemoteAddress 192.168.137.0/24 -Profile Private -Action Allow -Enabled True
#
# New-NetFirewallRule -DisplayName "KeepPeek WebRTC Media (UDP)" `
#   -Direction Inbound -Protocol UDP `
#   -RemoteAddress 192.168.137.0/24 -Profile Private -Action Allow -Enabled True
```

#### Fallback: single-executable rule (if you cannot use `Private` + `NotifyOnListen False`)

If your host must stay on `Public` or keep `NotifyOnListen True`, delete any auto-created `Block` rule and allow the active binary after each upgrade. Replace `$exe` with `C:\Program Files\KeepPeek\keeppeek.exe` for standard installs:

```powershell
$exe = (Get-Process keeppeek | Select-Object -First 1).Path
Get-NetFirewallApplicationFilter |
  Where-Object { $_.Program -eq $exe } |
  ForEach-Object { Get-NetFirewallRule -AssociatedNetFirewallApplicationFilter $_ } |
  Where-Object { $_.Direction -eq "Inbound" -and $_.Action -eq "Block" } |
  Remove-NetFirewallRule

New-NetFirewallRule -DisplayName "KeepPeek Inbound (Battery Push & BCUDP)" `
  -Direction Inbound -Program $exe -Action Allow -Profile Any -Enabled True
```

> **Port-scoped TCP rules:** Even with port-scoped TCP rules (`2121`, `2122–2150`, `2525`, `8081`), delete any auto-created `Inbound` `Block` rules on `keeppeek.exe`. Allow inbound UDP from your camera subnet when `transport = "udp"` (BCUDP) is active because BCUDP replies use OS-assigned ephemeral UDP ports. Also allow inbound UDP from your viewing LAN CIDR(s) because live WebRTC sessions (`src/webrtc.rs`) bind ephemeral UDP ports across devices and subnets.

### Linux (`ufw`, `firewalld`, and Docker)

Linux host firewalls filter by port and connection tracking rather than binary path, so `keeppeek-supervisor` updates keep your rules intact. Two battery-camera caveats apply:

- **Stateful UDP conntrack (`BCUDP discovery timed out`):** Reolink BCUDP (`transport = "udp"`) can receive unicast `D2C_C_R` camera replies that stateful `conntrack` (`ESTABLISHED,RELATED`) fails to match. Allow inbound UDP from your camera IP or subnet if discovery or waking stalls.
- **Docker host binding and NAT:** Docker port publishing inserts `iptables` or `nftables` rules ahead of `ufw` `INPUT`. Bind published ports to your host's LAN IPv4 and set `camera_ingest.ftp.public_ip = "<HOST_LAN_IPV4>"` so FTP `PASV` returns a reachable LAN address without WAN exposure. Alternatively, run KeepPeek with `--network host` so FTP `PASV` and BCUDP broadcast discovery work without NAT.

For **Ubuntu/Debian (`ufw`)**, scope rules to your camera subnet CIDR (for example `192.168.6.0/24`):

```sh
CAMERA_NET="192.168.6.0/24"   # Replace with your camera LAN or VLAN CIDR

sudo ufw allow from "$CAMERA_NET" to any port 2121 proto tcp
sudo ufw allow from "$CAMERA_NET" to any port 2122:2150 proto tcp
sudo ufw allow from "$CAMERA_NET" to any port 2525 proto tcp
# Allow BCUDP UDP replies from battery cameras (or narrow to specific camera IPs):
sudo ufw allow from "$CAMERA_NET" proto udp
# Optional: if also running [battery_wake] on fixed ports 9999 and 58200:
sudo ufw allow from "$CAMERA_NET" to any port 9999 proto udp
sudo ufw allow from "$CAMERA_NET" to any port 58200 proto udp

sudo ufw status numbered
```

For **RHEL / Fedora / Rocky (`firewalld`)**, add persistent rich rules to your active zone (for example `--zone=public` or `--zone=internal`):

```sh
CAMERA_NET="192.168.6.0/24"   # Replace with your camera LAN or VLAN CIDR

for rule in \
  "rule family=ipv4 source address=${CAMERA_NET} port port=2121 protocol=tcp accept" \
  "rule family=ipv4 source address=${CAMERA_NET} port port=2122-2150 protocol=tcp accept" \
  "rule family=ipv4 source address=${CAMERA_NET} port port=2525 protocol=tcp accept" \
  "rule family=ipv4 source address=${CAMERA_NET} protocol value=udp accept"; do
  sudo firewall-cmd --permanent --add-rich-rule="$rule"
done

sudo firewall-cmd --reload
sudo firewall-cmd --list-rich-rules
```

For **Docker port publishing**, bind explicitly to the LAN interface IP:

```sh
docker run ... \
  -p 192.168.1.10:2121:2121 \
  -p 192.168.1.10:2122-2150:2122-2150 \
  -p 192.168.1.10:2525:2525 \
  -p 192.168.1.10:9999:9999/udp \
  -p 192.168.1.10:58200:58200/udp
```

Set `camera_ingest.ftp.public_ip = "192.168.1.10"` in `config.toml`. Omit this when using `--network host`.

### macOS (Application Firewall and Local Network privacy)

macOS applies three host controls that affect battery camera push ingest and BCUDP UDP traffic:

1. **macOS Application Firewall (`socketfilterfw`):** Apple's Application Firewall tracks binaries by app bundle, path, and code signature. Open **System Settings → Network → Firewall → Options…**:
   - Check that **Block all incoming connections** is **off**.
   - Set KeepPeek (`KeepPeek.app` or the `keeppeek` binary) to **Allow incoming connections**. This covers inbound FTP (`2121`, `2122–2150`), SMTP (`2525`), and ephemeral BCUDP UDP replies.
   - Supervised upgrades (`~/Library/Application Support/keeppeek/supervisor/versions/<slot_id>/keeppeek`) and unsigned local builds run from new paths. macOS may treat each new path as a separate executable and block incoming traffic until you allow it again:

```sh
# 1. Inspect Application Firewall status and KeepPeek entries
/usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate
/usr/libexec/ApplicationFirewall/socketfilterfw --listapps | grep -i -A 1 keeppeek

# 2. Allow KeepPeek.app or the running standalone/supervised keeppeek binary
# Use "/Applications/KeepPeek.app" or resolve the live server binary path:
APP="$(pgrep -x keeppeek | head -n1 | xargs ps -p | awk 'NR==2 {print $4}')"
sudo /usr/libexec/ApplicationFirewall/socketfilterfw --add "$APP"
sudo /usr/libexec/ApplicationFirewall/socketfilterfw --unblockapp "$APP"
```

2. **Local Network privacy (macOS 15 Sequoia and newer):** Enable **System Settings → Privacy & Security → Local Network** for KeepPeek. Also enable it for the terminal app or `launchd` runner if you run a standalone binary directly. Without Local Network access, outgoing LAN sockets and BCUDP UDP discovery (`BCUDP discovery timed out`) fail even when the firewall allows incoming traffic.
3. **Custom `pf` packet filter:** If you maintain custom `/etc/pf.conf` rules, allow incoming camera-LAN traffic on TCP `2121`, `2122:2150`, and `2525`. Also allow UDP from camera IPs for BCUDP, plus UDP `9999` and `58200` when you enable `[battery_wake]`.

> **Security warning — keep ingest strictly on your LAN:**
>
> - **Never** port-forward FTP (`2121`, `2122–2150`) or SMTP (`2525`) from your router to the public internet. Local FTP and SMTP here use unencrypted LAN protocols for trusted camera traffic only.
> - KeepPeek authenticates every FTP and SMTP login against `[[camera_ingest.sources]]` and checks that the TCP source IP matches `source.ip` or `trusted_proxy`. It rejects active `PORT`/`EPRT` FTP mode (preventing FTP bounce attacks) and rejects `..` path traversal. It stores uploaded media in its catalog instead of writing arbitrary camera filenames directly to the filesystem.
> - Store ingest passwords in `secrets.toml` with `{secret:KEY}`. KeepPeek rejects inline plaintext passwords in `[camera_ingest]`.

## Example setup (Reolink Argus Solar)

### 1. Add secrets in `secrets.toml`

Add your camera login password and a dedicated push-ingest password to `secrets.toml` (replace placeholders locally):

```toml
ARGUS_CAMERA_PASS = "replace-with-camera-password"
ARGUS_INGEST_PASS = "replace-with-dedicated-ingest-password"
```

### 2. Configure the camera and `[camera_ingest]` in `config.toml`

```toml
[cameras.argus_solar]
ip = "192.168.6.142"
display_name = "Front Porch Solar"
username = "admin"
password = "{secret:ARGUS_CAMERA_PASS}"
uid = "95270001XXXXXXXX"
backend = "reo-proto"
transport = "udp"
recording_mode = "event-only"

[camera_ingest]
# Enable Option 1 (FTP), Option 2 (SMTP), or both:
[camera_ingest.ftp]
enabled = true
bind = "0.0.0.0:2121"
passive_port_min = 2122
passive_port_max = 2150

[camera_ingest.smtp]
enabled = true
bind = "0.0.0.0:2525"

[[camera_ingest.sources]]
ip = "192.168.6.142"
username = "argus_push"
password = "{secret:ARGUS_INGEST_PASS}"
protocols = ["ftp", "smtp"]
sleep_when_idle = true
smtp_wake_snapshot = true
smtp_wake_record_secs = 0
```

Restart KeepPeek after editing `config.toml` and `secrets.toml`. A complete starter pack (`examples/configs/03-battery-push-ingest/`) lives in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).

### 3. Configure the Reolink app

In the Reolink mobile or desktop app for your battery camera:

- **Option 1 (FTP):** Open **Camera Settings → Surveillance → FTP**:
  - **FTP Server:** `<KeepPeek-LAN-IP>`
  - **Port:** `2121`
  - **Username:** `argus_push`
  - **Password:** your `ARGUS_INGEST_PASS` value from `secrets.toml`
  - **Upload Content:** Choose Pictures (JPEG snapshots), Video (MP4 clips), or both. Enable the FTP schedule for motion/AI triggers.
  - **FTP Test:** KeepPeek acknowledges 0-byte and `.txt` FTP probes (`226 Transfer complete`) without logging false alarms.
- **Option 2 (Email / SMTP):** Open **Camera Settings → Surveillance → Email Alerts**:
  - **SMTP Server:** `<KeepPeek-LAN-IP>`
  - **Port:** `2525`
  - **SSL/TLS Encryption:** **Off / None** (LAN plaintext auth)
  - **Username:** `argus_push`
  - **Password:** your `ARGUS_INGEST_PASS` value from `secrets.toml`
  - **Sender / Recipient:** Enter any valid local address such as `argus@keeppeek.local`. KeepPeek ingests the alert locally and never relays outbound mail.
  - **Attachment:** Choose Pictures (for instant thumbnails without waking the camera) or Text only.
  - **Email Test:** KeepPeek acknowledges Reolink's `"Test Email"` probe (`250 OK`) without logging a false motion alarm.

After moving KeepPeek to a new host IP, check **FTP Server** and **SMTP Server** in the Reolink app. Update both target addresses to the new KeepPeek LAN IP.

## Notes on waking sleeping cameras

- If live view fails right after sleep because your router or Wi-Fi AP stops forwarding `192.168.x.x:2015` BCUDP packets, configure local Reolink P2P wake DNS redirection under [`[battery_wake]`](./configuration-reference.md#battery-wake).
- While a camera sleeps (`sleep_when_idle = true` with no active live session), KeepPeek suppresses continuous reconnect attempts and avoids offline or stream-error noise.
- On the **Dashboard** (`/`), sleeping battery tiles show `SLEEPING` and update immediately from incoming event JPEGs without waking the camera.
- While an active dashboard viewer stays open, each sleeping tile refreshes its cached still snapshot every 10 minutes. It prefers cached event stills first and otherwise wakes the camera briefly to capture one.
- When an event with recorded video arrives, the dashboard tile plays the uploaded motion clip inline and then returns to `SLEEPING`.
- On **`/events`**, opening an event (including notification deep links) plays the recorded clip inline in the detail drawer with a `Clip` / `Snapshot` toggle. If no recorded video exists, the drawer shows the snapshot preview.
