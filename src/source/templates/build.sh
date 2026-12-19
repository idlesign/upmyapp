set -eu
cd /tmp
cat > source.zip
/opt/uma/bin/uv --no-config --no-cache build --wheel --no-sources --out-dir dist source.zip >&2
set -- dist/*.whl
test "$#" -eq 1 && test -f "$1" || exit 1
printf '%s\n' "${1##*/}"
cat -- "$1"
