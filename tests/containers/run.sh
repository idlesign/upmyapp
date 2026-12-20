#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."

if [ "$#" -eq 0 ]; then
    set -- self_update uv lifecycle accounts approval restore network mdns mdns_failure services recovery api sources github index index_auth
fi

versions=${UBUNTU_VERSION:-"24.04 26.04"}
status=0
for version in $versions; do
    echo "Building Ubuntu $version"
    if ! image=$(docker build -q -f tests/containers/Dockerfile \
        --build-arg "UBUNTU_VERSION=$version" -t "upmyapp:containers-$version" .); then
        status=1
        continue
    fi
    for scenario do
        echo "Running $scenario on Ubuntu $version"
        docker run --rm --network none --read-only --tmpfs /tmp:size=16m \
            --cap-drop ALL --security-opt no-new-privileges "$image" "$scenario" || status=1
    done
done
exit "$status"
