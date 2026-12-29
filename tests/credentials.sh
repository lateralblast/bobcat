#!/usr/bin/env bash
# Fails when a file of the repository holds a credential: a private key, an access token, or a password or
# secret written with a literal value. It scans the files git tracks and the untracked ones that are not ignored
# (so a file you have not added yet is checked too). Prompts, placeholders, environment references and prose
# are not credentials. Usage:
#   tests/credentials.sh [dir]     (default: the repository this script is in; exit 0 clean, 1 found, 2 not a repository)
# Run by `cargo test` (tests/credentials.rs), by the GitHub Actions workflow and before `build.sh --release`.
set -u
root=$(cd "${1:-$(dirname "$0")/..}" && pwd) || exit 2
cd "$root" || exit 2
git rev-parse --git-dir >/dev/null 2>&1 || { echo "not a git repository: $root" >&2; exit 2; }

files=$({ git ls-files; git ls-files --others --exclude-standard; } | sort -u)

found=0
scan() {  # scan <label> <extended regex> [-i]: prints each hit, sets found
  local label="$1" pattern="$2" flags="${3:-}" hits
  hits=$(printf '%s\n' "$files" | while IFS= read -r f; do
    [ -f "$f" ] || continue
    grep -I -n -E $flags -- "$pattern" "$f" 2>/dev/null | sed "s|^|$f:|"
  done)
  if [ -n "$hits" ]; then
    echo "$label:"
    printf '%s\n' "$hits" | cut -c1-200 | sed 's/^/  /'
    found=1
  fi
}

# keys and tokens of known shapes
scan "private key" '-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY-----'
scan "AWS access key" 'AKIA[0-9A-Z]{16}'
scan "GitHub token" 'gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{20,}'
scan "Slack token" 'xox[abprs]-[A-Za-z0-9-]{10,}'
# a password, passphrase, secret, token or API key with a literal value: quoted (6+ characters, no spaces,
# no $, < or { so that a placeholder or a variable is not taken for one), or unquoted when it holds a digit (& = % are
# left out of the unquoted form: they are URL query separators)
name='[A-Za-z0-9_]*(PASS|PASSWD|PASSWORD|PASSPHRASE|SECRET|TOKEN|API_?KEY)[A-Za-z0-9_]*'
scan "password or secret with a literal value" "(^|[^A-Za-z0-9_])$name[\"']?[ \\t]*[:=][ \\t]*[\"'][^\"'\$<{ ]{6,}[\"']" -i
scan "password or secret with a literal value" "(^|[^A-Za-z0-9_])$name[\"']?[ \\t]*[:=][ \\t]*[A-Za-z0-9!@#^*_+./-]*[0-9][A-Za-z0-9!@#^*_+./-]{5,}" -i

if [ "$found" = 1 ]; then
  echo "credentials found: remove them, keep them outside the repository (environment, the keychain, a file in ~/.config) and rotate them if they were ever committed" >&2
  exit 1
fi
echo "no credentials in $(printf '%s\n' "$files" | grep -c .) files"
