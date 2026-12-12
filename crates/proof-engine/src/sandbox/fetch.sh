set -eu
mkdir -p "$HOME" node_modules
cp /proof-input/package.json /proof-input/package-lock.json .
node -e "$1"
npm ci --ignore-scripts --no-audit --no-fund --no-update-notifier \
    --fetch-retries=0 --registry=https://registry.npmjs.org/ \
    --cache=/workspace/.npm-cache >&2
mkdir -p node_modules
exec tar -cf - node_modules
