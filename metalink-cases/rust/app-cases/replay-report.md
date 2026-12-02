# App replay

Build: `test-env/replay-home.sh env/aria2-1.37.0/bin/aria2c --no-conf --dir=downloads --allow-overwrite=true --auto-file-renaming=false --all-proxy=http://127.0.0.1:9 --no-proxy=127.0.0.1,localhost --max-tries=1 --retry-wait=0 --ca-certificate=test-env/certs/ca.crt --summary-interval=0 --console-log-level=notice`

Passed: 14/14

Fallback rate: not reported by this build

Every case matches.
