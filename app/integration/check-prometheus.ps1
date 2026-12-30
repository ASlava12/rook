# Run from app in Windows with Ubuntu WSL and a preloaded Prometheus test image.
$ErrorActionPreference = 'Stop'
$fixture = (Resolve-Path "$PSScriptRoot/prometheus.yml").Path
$linux = (wsl.exe -d Ubuntu -- wslpath -a ($fixture.Replace('\','/'))).Trim()
if ($LASTEXITCODE -ne 0 -or !$linux.StartsWith('/')) { throw 'WSL path unavailable' }
$fixtureName='rook-check-'+[guid]::NewGuid().ToString('N')
$id = wsl.exe -d Ubuntu -- docker run --name $fixtureName --pull=never --rm -d -p 127.0.0.1::9090 --mount "type=bind,src=$linux,dst=/etc/prometheus/prometheus.yml,readonly" --tmpfs /prometheus:rw,mode=1777,size=96m prom/prometheus:v3.5.0
if ($LASTEXITCODE -ne 0 -or $id -notmatch '^[a-f0-9]{64}$') { throw 'Fixture did not start' }
$previous = $env:ROOK_TEST_PROM_PORT
$previousContainer=$env:ROOK_TEST_CONTAINER
$previousDistro=$env:ROOK_TEST_DISTRO
try {
 $binding = wsl.exe -d Ubuntu -- docker port $id 9090/tcp
 if ($binding -notmatch '^127\.0\.0\.1:(\d+)$') { throw 'No loopback binding' }
 $env:ROOK_TEST_PROM_PORT=$Matches[1]
 $env:ROOK_TEST_CONTAINER=$fixtureName
 $env:ROOK_TEST_DISTRO='Ubuntu'
 flutter test --no-pub integration/inventory_test.dart integration/prometheus_live_test.dart -r expanded
 if ($LASTEXITCODE -ne 0) { throw 'Prometheus check failed' }
} finally {
 $env:ROOK_TEST_CONTAINER=$previousContainer
 $env:ROOK_TEST_DISTRO=$previousDistro
 $env:ROOK_TEST_PROM_PORT=$previous
 wsl.exe -d Ubuntu -- docker stop --timeout 2 $id
}
