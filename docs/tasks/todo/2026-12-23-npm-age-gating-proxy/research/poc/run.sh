cd "$1"; export npm_config_update_notifier=false npm_config_fund=false
for M in rewrite keep; do P=$([ $M = rewrite ] && echo 48731 || echo 48732); MODE=$M PORT=$P node proxy.js & PID=$!; sleep 1
R=http://127.0.0.1:$P; D=$PWD/w-$M; rm -rf $D; mkdir -p $D/a; cd $D/a; echo '{"name":"a","version":"1.0.0"}'>package.json
N="npm --registry=$R/ --cache=$D/cache"
echo "##### $M: latest hidden"; curl -s -d '{"ms":["2.1.3"]}' $R/ctl >/dev/null; $N install ms 2>&1 | tail -4; grep -E '"(version|resolved)"' package-lock.json; curl -s $R/log
echo "## transitive: debug -> ms ^2.1.3 only hidden"; mkdir ../b; cd ../b; echo '{"name":"b","version":"1.0.0"}'>package.json; $N install debug 2>&1 | grep -v 'complete log' | head -6
echo "## approve (unhide) then repeat, warm client cache"; curl -s -d '{}' $R/ctl>/dev/null; $N install debug 2>&1 | tail -3; grep -E '"resolved"' package-lock.json; curl -s $R/log
echo "## npm ci with public lock, tarball hidden, cold cache"; mkdir ../c; cd ../c; echo '{"name":"c","version":"1.0.0","dependencies":{"ms":"2.1.3"}}'>package.json; npm install --package-lock-only --registry=https://registry.npmjs.org/ --cache=$D/c2 >/dev/null 2>&1; grep resolved package-lock.json; curl -s -d '{"ms":["2.1.3"]}' $R/ctl>/dev/null; npm --registry=$R/ --cache=$D/c3 ci 2>&1 | grep -v 'complete log'|head -5; curl -s $R/log
echo "## bun"; mkdir ../d; cd ../d; echo '{"name":"d","version":"1.0.0"}'>package.json; curl -s -d '{}' $R/ctl>/dev/null; BUN_INSTALL_CACHE_DIR=$D/bc bun add ms --registry=$R/ 2>&1|tail -3; curl -s $R/log
kill $PID; cd "$1"; done
