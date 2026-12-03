#!/usr/bin/env sh
# Install the MIRROR secret-scan pre-commit hook into this git checkout.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
hooks=$(git rev-parse --git-path hooks)
mkdir -p "$hooks"
if [ -e "$hooks/pre-commit" ] && ! grep -q "MIRROR pre-commit" "$hooks/pre-commit"; then
  echo "A different pre-commit hook exists at $hooks/pre-commit; call $here/pre-commit from it." >&2
  exit 1
fi
printf '#!/usr/bin/env sh\n# MIRROR pre-commit (installed by mirror/scripts/install-hooks.sh)\nexec python3 "%s/pre-commit" "$@"\n' "$here" > "$hooks/pre-commit"
chmod +x "$hooks/pre-commit"
echo "installed $hooks/pre-commit"
