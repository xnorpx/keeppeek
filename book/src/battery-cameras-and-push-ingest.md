# Battery cameras and push ingest

Battery- and solar-powered IP cameras (such as Reolink Argus models) sleep most of the time to conserve battery. Opening a 24/7 video connection to them keeps their radio and encoder awake and drains the battery quickly.

KeepPeek supports **push ingest** (`[camera_ingest]`) paired with **sleep-when-idle ("Peek") mode** so you get motion events, snapshots, and recorded clips without keeping the camera awake continuously:

- While no one is watching live video and no wake lease is active, KeepPeek leaves the camera asleep (`sleep_when_idle = true`) and marks its health status as `battery_sleeping`.
- When motion/PIR wakes the camera, the camera pushes a snapshot, MP4 clip, or email alert to KeepPeek's local FTP or SMTP listener before returning to sleep.
- When you open live view in KeepPeek, KeepPeek wakes the camera on demand and cleanly disconnects once you leave.

```mermaid
flowchart LR
    S["Sleeping camera (battery_sleeping)"] -->|"PIR motion"| M["Camera wakes briefly"]
    M -->|"FTP 2121 or SMTP 2525"| I["KeepPeek local ingest"]
    I -->|"Store clip, JPEG, event"| C["Catalog and dashboard tile"]
    M -->|"Upload done"| S
    V["Operator opens live view"] -->|"BCUDP or battery_wake"| W["On-demand live stream"]
    W -->|"Viewer leaves"| S
```

## Choosing Option 1 (FTP), Option 2 (SMTP), or both

You can enable FTP, SMTP, or both simultaneously in `config.toml` and assign `protocols = ["ftp"]`, `["smtp"]`, or `["ftp", "smtp"]` per camera:

| Option                   | How it works                                                                                                                    | Power impact             | Best for                                                                                                    |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------- | ------------------------ | ----------------------------------------------------------------------------------------------------------- |
| **Option 1: Local FTP**  | Camera uploads JPEG snapshots and/or MP4 motion clips straight to KeepPeek's local FTP listener (`2121` + passive `2122–2150`). | Lowest extra power draw  | Capturing both thumbnails and recorded clips while the camera is already awake for motion.                  |
| **Option 2: Local SMTP** | Camera sends an email alert to KeepPeek's local SMTP listener (`2525`) with optional attached JPEG snapshots and subject cues.  | Low (or medium on wake)  | Lightweight motion/AI notifications when FTP isn't desired, or pairing with FTP for faster text-based cues. |
| **Both FTP + SMTP**      | Enables both listeners so each camera can use FTP for clips/snapshots, SMTP for email alerts, or both independently.            | Depends on per-cam setup | Mixed camera fleets or using FTP for full MP4 clips while testing SMTP notifications.                       |

### How SMTP fallback options work

- **`smtp_wake_snapshot = true`** (default): If an email alert arrives **without** a JPEG attachment, KeepPeek opens one short Baichuan session (`10s` budget) to grab a snapshot thumbnail and then disconnects immediately. When the email already carries a JPEG attachment, no wake-up grab is performed.
- **`smtp_wake_record_secs`** (`0` by default): Optional short wake window (in seconds, max `300`) that wakes the live Baichuan worker briefly on an email alert to capture additional footage. Leave at `0` if FTP is already uploading MP4 clips.

## Ports and firewall rules

Unlike outgoing pulls from KeepPeek to a camera, **FTP and SMTP push require the camera to initiate incoming TCP connections to your KeepPeek host**. Make sure your OS firewall (Windows Defender Firewall, `ufw`, `firewalld`, macOS Application Firewall) and any VLAN/subnet ACLs permit these LAN connections.

| Port / Protocol             | Purpose                                            | Direction         | Default in `config.toml`                             | Required when                              |
| --------------------------- | -------------------------------------------------- | ----------------- | ---------------------------------------------------- | ------------------------------------------ |
| **TCP `2121`**              | Local FTP control channel                          | Camera → KeepPeek | `camera_ingest.ftp.bind = "0.0.0.0:2121"`            | `camera_ingest.ftp.enabled = true`         |
| **TCP `2122–2150`**         | Local FTP passive (`PASV`/`EPSV`) data             | Camera → KeepPeek | `passive_port_min = 2122`, `passive_port_max = 2150` | `camera_ingest.ftp.enabled = true`         |
| **TCP `2525`**              | Local SMTP email alert listener                    | Camera → KeepPeek | `camera_ingest.smtp.bind = "0.0.0.0:2525"`           | `camera_ingest.smtp.enabled = true`        |
| **UDP ephemeral (inbound)** | Reolink BCUDP discovery return packets (`D2C_C_R`) | Camera → KeepPeek | OS-assigned UDP socket on `keeppeek` binary          | Reolink cameras with `transport = "udp"`   |
| **UDP `9999` & `58200`**    | Local `[battery_wake]` P2P wake middleman          | Camera ↔ KeepPeek | `middleman_port = 9999`, `register_port = 58200`     | `[battery_wake].enabled = true` (optional) |

### Host firewall checklist

- **Why battery cameras break while wired cameras still work:** Wired RTSP and Baichuan TCP cameras use outgoing connections initiated by KeepPeek. Battery cameras (such as Reolink Argus) depend on **inbound** TCP connections for FTP (`2121`, `2122–2150`) and SMTP (`2525`), plus **inbound UDP return packets on OS-assigned ephemeral ports** when `transport = "udp"` (BCUDP discovery replies `D2C_C_R`) and optional `[battery_wake]` UDP (`9999`, `58200`).
- **Routed VLANs and multi-subnet LANs:** Do not restrict firewall rules to local subnet only (`LocalSubnet` on Windows) when cameras sit on another routed subnet or VLAN (for example, host on `192.168.137.0/24` and Argus Solar on `192.168.6.0/24`). Allow the explicit camera/LAN CIDR(s) in both your host firewall and any router/VLAN ACLs.
- **Multi-NIC / Docker / VLAN / NAT hosts (`public_ip`):** During FTP `PASV`, KeepPeek must tell the camera which IPv4 address to open the data socket to. By default KeepPeek reads the local IPv4 address from the accepted control socket, which works on normal LANs. If KeepPeek runs behind Docker port publishing or NAT where that address differs from the IP the camera routes to, set `camera_ingest.ftp.public_ip = "<KEEPPEEK_LAN_IPV4>"`.
- **Same-host port collision:** Unprivileged ports `2121` and `2525` avoid root/`CAP_NET_BIND_SERVICE` requirements on Linux/macOS and avoid conflicting with existing system daemons. Do not reuse `2121` or `2525` inside `passive_port_min..=passive_port_max`.

### Windows Defender Firewall (including supervised upgrades and routed VLANs)

On Windows hosts, watch out for four behaviors that specifically affect battery cameras while wired TCP cameras continue working normally:

- **Auto-created `Block` rules override `Allow` rules:** When `keeppeek.exe` listens in the background without an accepted firewall prompt (or when a LAN NIC is on the **Public** Windows network profile), Windows Defender Firewall often auto-creates `Inbound` **`Block`** rules for that executable. In Windows Defender Firewall, an explicit `Block` rule overrides any `Allow` rule—even port-based `Allow` rules for `2121`, `2122–2150`, or `2525`. You must delete the `Block` rule for that executable before inbound traffic works.
- **Supervised / versioned binary paths:** `keeppeek-supervisor` runs each version from a new content-addressed path under `<config_dir>\supervisor\versions\<slot_id>\keeppeek.exe` (`%APPDATA%\keeppeek\...` for interactive logins, or the service user's profile such as `C:\Windows\System32\config\systemprofile\AppData\Roaming\keeppeek\...` when running as `LocalSystem`). Every upgrade or staged local build runs from a new executable path, so Windows treats it as a separate application and can auto-block inbound traffic again until updated rules cover the new path.
- **Routed VLANs / multi-subnet LANs:** Do not use `-RemoteAddress LocalSubnet` if your cameras live on a different routed subnet or VLAN than your KeepPeek host. Restrict `-RemoteAddress` to your explicit camera/LAN CIDR(s) (or `Any` on an isolated firewalled LAN).
- **Quick symptom check:** If FTP/SMTP uploads stop arriving or live view/wakes fail with `BCUDP discovery timed out` right after installing or upgrading KeepPeek while wired TCP cameras remain healthy, inspect the firewall rules for the active `keeppeek.exe` path.

Run these commands in an **Administrator** PowerShell prompt to inspect rules or configure the recommended permanent setup (so `keeppeek-supervisor` updates do **not** require re-creating rules on every new version path):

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

Once configured, these version-independent (`Program: Any`) rules remain valid across `keeppeek-supervisor` updates without per-version firewall changes:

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
# add one Program: Any TCP rule for your configured HTTP port (default 8081) scoped to your LAN CIDR:
# New-NetFirewallRule -DisplayName "KeepPeek Web UI (TCP)" `
#   -Direction Inbound -Protocol TCP -LocalPort 8081 `
#   -RemoteAddress 192.168.137.0/24 -Profile Private -Action Allow -Enabled True
```

#### Fallback: single-executable rule (if you cannot use `Private` + `NotifyOnListen False`)

If your environment requires staying on the `Public` profile or keeping `NotifyOnListen True`, delete any auto-created `Block` rule and allow the active executable after each upgrade (replace `$exe` with `C:\Program Files\KeepPeek\keeppeek.exe` for standard installs):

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

> **Note on port-scoped TCP rules:** If your security policy prefers port-scoped TCP rules (`2121`, `2122–2150`, `2525`) instead of an unrestricted program rule, you still must ensure there are no auto-created `Inbound` `Block` rules on `keeppeek.exe` **and** permit inbound UDP from your camera subnet whenever using `transport = "udp"` (BCUDP), because BCUDP reply sockets use OS-assigned ephemeral UDP ports.

### Linux (`ufw`, `firewalld`, and Docker)

Linux host firewalls filter by port and connection-tracking state rather than executable path, so `keeppeek-supervisor` version path changes do not reset your rules. Two battery-camera caveats apply:

- **Stateful UDP conntrack (`BCUDP discovery timed out`):** Reolink BCUDP (`transport = "udp"`) can receive unicast `D2C_C_R` replies from the camera whose source port or pre-reply broadcast timing is not matched by stateful `conntrack` rules (`ESTABLISHED,RELATED`). Allow inbound UDP from your camera's IP/subnet if discovery or waking stalls.
- **Docker host binding and NAT:** Publishing ports in Docker on Linux inserts `iptables`/`nftables` rules ahead of `ufw` `INPUT` rules. Bind published ports to your host's LAN IPv4 (and set `camera_ingest.ftp.public_ip = "<HOST_LAN_IPV4>"`) so FTP `PASV` returns a reachable address without exposing push ingest on a WAN interface—or run KeepPeek with `--network host` so both FTP `PASV` and broadcast BCUDP UDP discovery work without NAT.

For **Ubuntu/Debian (`ufw`)**, scope rules to your camera subnet CIDR (for example `192.168.6.0/24` on a routed camera VLAN, or your LAN subnet):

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

For **RHEL / Fedora / Rocky (`firewalld`)**, add persistent rich rules for your active zone (for example `--zone=public` or `--zone=internal`):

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

And set `camera_ingest.ftp.public_ip = "192.168.1.10"` in `config.toml` (not needed if using `--network host`).

### macOS (Application Firewall and Local Network privacy)

macOS applies two separate host controls that affect battery camera push ingest and BCUDP UDP traffic:

1. **macOS Application Firewall (`socketfilterfw`):** Like Windows Defender Firewall, Apple's Application Firewall tracks binaries by app bundle / executable path and code signature. Check **System Settings → Network → Firewall → Options…**:
   - Confirm **Block all incoming connections** is **off**.
   - Ensure KeepPeek (`KeepPeek.app` or the supervised/standalone `keeppeek` binary) is listed as **Allow incoming connections** (covers inbound FTP `2121` / `2122–2150`, SMTP `2525`, and ephemeral BCUDP UDP return packets).
   - If you run supervised upgrades (`~/Library/Application Support/keeppeek/supervisor/versions/<slot_id>/keeppeek`) or unsigned/ad-hoc local builds, macOS may treat each new version path as a separate executable and prompt or block incoming connections again until re-allowed:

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

2. **Local Network privacy (macOS 15 Sequoia and newer):** Separate from the firewall, **System Settings → Privacy & Security → Local Network** must be enabled for KeepPeek (and for the terminal app or `launchd` runner if you invoke a standalone `keeppeek` binary directly). If Local Network access is disabled, outgoing LAN sockets and BCUDP UDP discovery (`BCUDP discovery timed out`) fail even when the firewall allows incoming connections.
3. **Custom `pf` packet filter:** If you maintain custom `/etc/pf.conf` rules on the Mac host, ensure incoming connections from your camera LAN/VLAN CIDR are permitted on TCP `2121`, `2122:2150`, `2525` (and UDP from the camera IP for BCUDP / UDP `9999` & `58200` when `[battery_wake]` is enabled).

> **Security warning — keep ingest strictly on your LAN:**
>
> - **Never** port-forward FTP (`2121`, `2122–2150`) or SMTP (`2525`) from your router to the public internet. Local FTP and SMTP here are unencrypted LAN protocols intended only for trusted local camera traffic.
> - KeepPeek authenticates every FTP/SMTP login against `[[camera_ingest.sources]]`, verifies the TCP source IP matches `source.ip` (or `trusted_proxy`), rejects active `PORT`/`EPRT` FTP mode (preventing FTP bounce attacks), rejects `..` path traversal, and stores uploaded media safely in KeepPeek's catalog without writing arbitrary camera filenames directly to the OS filesystem.
> - Always store ingest passwords in `secrets.toml` with `{secret:KEY}`; KeepPeek rejects inline plaintext passwords in `[camera_ingest]`.

## Example setup (Reolink Argus Solar)

### 1. Add secrets in `secrets.toml`

Add both your camera login password and a dedicated password for push ingest (replace placeholders locally):

```toml
ARGUS_CAMERA_PASS = "replace-with-camera-password"
ARGUS_INGEST_PASS = "replace-with-dedicated-ingest-password"
```

### 2. Configure the camera and `[camera_ingest]` in `config.toml`

```toml
[cameras.argus_solar]
ip = "192.168.6.142"
name = "argus_solar"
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

Restart KeepPeek after updating `config.toml` and `secrets.toml`. A complete validated battery-camera starter pack (`examples/configs/03-battery-push-ingest/`) is available in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).

### 3. Configure the Reolink app

In the Reolink mobile or desktop app for your battery camera:

- **Option 1 (FTP):** Open **Camera Settings → Surveillance → FTP**:
  - **FTP Server:** `<KeepPeek-LAN-IP>`
  - **Port:** `2121`
  - **Username:** `argus_push`
  - **Password:** your `ARGUS_INGEST_PASS` value from `secrets.toml`
  - **Upload Content:** Choose Pictures (JPEG snapshots), Video (MP4 clips), or both, and enable the FTP schedule for motion/AI triggers.
  - **FTP Test:** KeepPeek acknowledges 0-byte / `.txt` FTP probes (`226 Transfer complete`) without polluting your timeline with false alarms.
- **Option 2 (Email / SMTP):** Open **Camera Settings → Surveillance → Email Alerts**:
  - **SMTP Server:** `<KeepPeek-LAN-IP>`
  - **Port:** `2525`
  - **SSL/TLS Encryption:** **Off / None** (LAN plaintext auth)
  - **Username:** `argus_push`
  - **Password:** your `ARGUS_INGEST_PASS` value from `secrets.toml`
  - **Sender / Recipient:** Any valid local placeholder address such as `argus@keeppeek.local` (KeepPeek does not relay outbound mail; it ingests the alert locally).
  - **Attachment:** Pictures (recommended for instant thumbnails without waking the camera) or Text only.
  - **Email Test:** KeepPeek acknowledges Reolink's `"Test Email"` probe (`250 OK`) without logging a false motion alarm.

## Notes on waking sleeping cameras

- If you access the live tile in KeepPeek shortly after the camera went to sleep and the camera's router or Wi-Fi AP no longer forwards direct `192.168.x.x:2015` BCUDP discovery packets while sleeping, see [`[battery_wake]`](./configuration-reference.md#battery-wake) for setting up local Reolink P2P wake middleman DNS redirection.
- Whenever a camera is sleeping (`sleep_when_idle = true` and not currently connected for live viewing), KeepPeek suppresses continuous reconnect attempts and does not emit offline/stream-error noise while idle.
- On the **Dashboard** (`/`), sleeping battery tiles stay in a `SLEEPING` state, update immediately from incoming event JPEGs without waking the camera, and—while an active dashboard viewer is open—refresh their cached still snapshot every 10 minutes (preferring cached event stills first when present, otherwise briefly waking the sleeping camera to capture one); when an event notification with recorded video arrives, the tile plays the uploaded motion clip inline before returning to `SLEEPING`. In **`/events`**, opening an event (including notification deep links) plays the recorded clip inline in the detail drawer alongside a `Clip` / `Snapshot` toggle whenever recorded video exists for that event, falling back to the snapshot preview when no recorded video is available.
