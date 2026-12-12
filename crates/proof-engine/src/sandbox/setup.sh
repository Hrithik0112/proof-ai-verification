set -eu
mkdir -p "$HOME"
cp -R /proof-input/. /workspace/
if [ -f /proof-dependencies.tar ]; then
    tar -xf /proof-dependencies.tar -C /workspace
fi
exec "$@"
