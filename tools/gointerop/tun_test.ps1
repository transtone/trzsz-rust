param(
    [ValidateSet('up', 'down')][string]$Mode = 'up',
    [switch]$Connector,      # client installs a tunnel connector (like tssh)
    [switch]$NoServerTunnel, # TRZSZ_TUNNEL=0 on the server
    [int]$Size = 200000
)
$root = 'C:\Users\dev\Documents\code\trzsz-go'
$harness = Join-Path $root 'gointerop\harness.exe'
$tmp = $env:TEMP

$payload = Join-Path $tmp 'tun-payload.bin'
$bytes = New-Object byte[] $Size
(New-Object System.Random 11).NextBytes($bytes)
[System.IO.File]::WriteAllBytes($payload, $bytes)

$work = Join-Path $tmp ('tun-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null

# Field-like server: non-Windows dialect.
$env:TRZSZ_AFFECTED_BY_WINDOWS = '0'
if ($NoServerTunnel) { $env:TRZSZ_TUNNEL = '0' } else { Remove-Item Env:\TRZSZ_TUNNEL -ErrorAction SilentlyContinue }

$raw = Join-Path $tmp 'tun-raw.bin'
if ($Mode -eq 'down') {
    $env:SERVER_ARGS = $payload
    $all = @('-server', (Join-Path $root 'target\release\tsz.exe'), '-download', $work, '-raw', $raw)
} else {
    $env:SERVER_ARGS = ''
    $all = @('-server', (Join-Path $root 'target\release\trz.exe'), '-cwd', $work, '-upload', $payload, '-raw', $raw)
}
if ($Connector) { $all += '-tunnel' }

Write-Output ("mode=$Mode connector=" + [bool]$Connector + " noServerTunnel=" + [bool]$NoServerTunnel + " size=$Size")
& $harness @all 2>&1 | Where-Object { $_ -notmatch '^t=|\btransferring=' } | Select-Object -First 4

$saved = Get-ChildItem $work -File -ErrorAction SilentlyContinue | Select-Object -First 1
if ($saved) {
    $same = (Get-FileHash $saved.FullName).Hash -eq (Get-FileHash $payload).Hash
    Write-Output ('saved=' + $saved.Length + ' hash-match=' + $same)
} else { Write-Output 'NOTHING-SAVED' }
Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
