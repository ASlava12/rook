# Run in app with Ubuntu WSL and grafana/grafana:12.3.1 preloaded.
$ErrorActionPreference = 'Stop'
$previous = $env:ROOK_TEST_GRAFANA_PORT
$id = wsl.exe -d Ubuntu --exec docker run --pull=never --rm -d -p 127.0.0.1::3000 `
  --tmpfs /var/lib/grafana:rw,mode=1777,size=128m `
  -e GF_SECURITY_DISABLE_INITIAL_ADMIN_CREATION=true -e GF_ANALYTICS_REPORTING_ENABLED=false `
  -e GF_ANALYTICS_CHECK_FOR_UPDATES=false -e GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false `
  -e GF_PLUGINS_PREINSTALL_DISABLED=true grafana/grafana:12.3.1
if ($LASTEXITCODE -ne 0 -or $id -notmatch '^[a-f0-9]{64}$') { throw 'Fixture did not start' }
try {
  $binding = wsl.exe -d Ubuntu --exec docker port $id 3000/tcp
  if ($binding -notmatch '^127\.0\.0\.1:(\d+)$') { throw 'No loopback binding' }
  $env:ROOK_TEST_GRAFANA_PORT = $Matches[1]
  flutter test --no-pub integration/grafana_live_test.dart -r expanded
  if ($LASTEXITCODE -ne 0) { throw 'Grafana health check failed' }
} finally {
  $env:ROOK_TEST_GRAFANA_PORT = $previous
  wsl.exe -d Ubuntu --exec docker stop --timeout 3 $id
}
