#!/usr/bin/env bash
# F-Droid's own checks of the recipe, against today's fdroiddata: `fdroid lint`, and
# `fdroid rewritemeta` must have nothing to change. Runs in a container of their image with
# the checkout at /hollow.
set -euxo pipefail
APPID=com.anonlisten.hollow
# shellcheck source=scripts/fdroid/retry.sh
. /hollow/scripts/fdroid/retry.sh
# Neither of the two checks below looks at the app's source, and F-Droid's build stops at an
# `rm` path that is gone.
python3 - "/hollow/scripts/fdroid/$APPID.yml" <<'PY'
import glob, sys, yaml
gone = {p for b in yaml.safe_load(open(sys.argv[1]))['Builds'] for p in b['rm'] if not glob.glob('/hollow/' + p)}
if gone:
    sys.exit(f'lint_recipe: rm names paths that are not in the tree: {sorted(gone)}')
PY
retry apt-get update -qq
S=/home/vagrant/fdroidserver
rm -rf "$S"
retry git clone -q --depth 1 https://gitlab.com/fdroid/fdroidserver.git "$S"
cd "$(mktemp -d)"
retry git clone -q --depth 1 --filter=blob:none --sparse https://gitlab.com/fdroid/fdroiddata.git .
git sparse-checkout set config srclibs
mkdir -p metadata
cp "/hollow/scripts/fdroid/$APPID.yml" metadata/
# Settings of their server the checks never use.
export keystore=none keystorepass=none keypass=none serverwebroot=/tmp gpghome=/tmp PYTHONPATH="$S"
"$S/fdroid" lint -v "$APPID"
"$S/fdroid" rewritemeta "$APPID"
diff "/hollow/scripts/fdroid/$APPID.yml" "metadata/$APPID.yml"
