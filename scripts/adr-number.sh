#!/bin/sh
# Claims ADR numbers on GitHub issues, so two pull requests never take the
# same one (docs/adr/README.md, ADR 0148).
#
#   scripts/adr-number.sh next                    the next free number
#   scripts/adr-number.sh claim <issue>           claim it on <issue>, and print it
#   scripts/adr-number.sh check <number> <issue>  whether <issue> holds the claim
#
# A claim is an issue or pull request comment with a line `Claims ADR NNNN`.
# The next free number comes after every record on main and in this checkout,
# every record an open pull request adds, and every claim. When two claims
# meet, the earlier comment keeps the number. Needs `gh` signed in; `claim`
# also needs it able to comment, and `next` then `check` do without.
set -eu

cd "$(dirname "$0")/.."

repo=${SILT_REPO:-$(git remote get-url origin 2>/dev/null | sed -n 's#.*github\.com[:/]\([^/]*/[^/.]*\).*#\1#p')}
repo=${repo:-Urcra/silt}

die() {
  echo "adr-number: $*" >&2
  exit 1
}

# The issues and pull requests with a claim: those search finds, and those
# commented on in the last two hours, which search may not have indexed yet.
claimed_on() {
  for kind in issue pr; do
    gh api -X GET search/issues --paginate -f q="repo:$repo is:$kind \"Claims ADR\" in:comments" --jq '.items[].number'
  done
  since=$(date -u -d '2 hours ago' +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -v-2H +%Y-%m-%dT%H:%M:%SZ)
  gh api --paginate "repos/$repo/issues/comments?since=$since&per_page=100" \
    --jq '.[] | select(.body | test("(?m)^Claims ADR [0-9]{4}")) | .issue_url | split("/") | last'
}

# Every claim, as `<number> <comment id> <issue>`, the earliest comment first.
claims() {
  for issue in $(claimed_on | sort -un); do
    gh api --paginate "repos/$repo/issues/$issue/comments?per_page=100" \
      --jq '.[] | . as $c | [.body | scan("(?m)^Claims ADR ([0-9]{4})\\b")] | .[] | "\(.[0]) \($c.id) \($c.issue_url | split("/") | last)"'
  done | sort -k2,2n
}

# The numbers of the records here, on main, and added by open pull requests.
records() {
  ls docs/adr
  if git fetch -q origin main 2>/dev/null; then
    git ls-tree --name-only FETCH_HEAD docs/adr/
  else
    echo "adr-number: couldn't fetch main; counting the records here and on GitHub only" >&2
  fi
  for pr in $(gh api --paginate "repos/$repo/pulls?state=open&per_page=100" --jq '.[].number'); do
    gh api --paginate "repos/$repo/pulls/$pr/files?per_page=100" \
      --jq '.[] | select(.status == "added" or .status == "renamed") | .filename | select(startswith("docs/adr/"))'
  done
}

numbers_taken() {
  records | sed -n 's#^\(docs/adr/\)\{0,1\}\([0-9][0-9][0-9][0-9]\)-.*\.md$#\2#p'
  claims | cut -d' ' -f1
}

next() {
  highest=$(numbers_taken | sed 's/^0*//' | sort -n | tail -n 1)
  printf '%04d\n' $(( ${highest:-0} + 1 ))
}

# Succeeds when the earliest claim on <number> is <issue>'s and no record on
# main has the number already.
check() {
  number=$1 issue=$2
  if git fetch -q origin main 2>/dev/null && git ls-tree --name-only FETCH_HEAD docs/adr/ | grep -q "^docs/adr/$number-"; then
    echo "ADR $number is on main already" >&2
    return 1
  fi
  first=$(claims | awk -v n="$number" '$1 == n { print $3; exit }')
  if [ -z "$first" ]; then
    echo "nobody claims ADR $number" >&2
    return 1
  elif [ "$first" != "$issue" ]; then
    echo "#$first claimed ADR $number first" >&2
    return 1
  fi
  echo "#$issue holds ADR $number"
}

claim() {
  issue=$1
  for _ in 1 2 3 4 5; do
    number=$(next)
    id=$(gh api -X POST "repos/$repo/issues/$issue/comments" -f body="Claims ADR $number" --jq .id)
    if check "$number" "$issue" >/dev/null 2>&1; then
      echo "$number"
      return 0
    fi
    gh api -X DELETE "repos/$repo/issues/comments/$id" >/dev/null
    echo "adr-number: ADR $number was claimed at the same time; claiming the next" >&2
  done
  die "couldn't claim a number after five tries"
}

command -v gh >/dev/null || die "needs the GitHub CLI, gh"
case "${1:-}" in
  next) next ;;
  claim) [ $# -eq 2 ] || die "usage: $0 claim <issue>"; claim "$2" ;;
  check) [ $# -eq 3 ] || die "usage: $0 check <number> <issue>"; check "$2" "$3" ;;
  *) die "usage: $0 next | claim <issue> | check <number> <issue>" ;;
esac
