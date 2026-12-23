#!/usr/bin/env bash
# helm-push-retry.sh — `helm push` a packaged chart to an OCI registry, retrying
# the SAME archive when the registry briefly cannot read back what it was sent.
#
# Why: `helm push` uploads the chart's manifest by digest and then immediately
# fetches it again to attach the version tag. GHCR is not always read-after-write
# consistent, so that fetch can answer
#   failed to perform "Tag" on destination: sha256:...: not found
# for a manifest it has in fact stored (the digest answers 200 moments later; the
# tag is simply never attached). Re-running the whole CI job does not help: it
# re-packages the chart, which yields a NEW digest and hits the same window
# again. Re-pushing the SAME .tgz re-sends the digest the registry now holds, so
# the tag step finds it.
#
# Only a failure is retried; the archive is never rebuilt here, so every attempt
# publishes byte-identical content.
#
# Usage:
#   scripts/helm-push-retry.sh <chart.tgz> <oci://registry/path>
# Env:
#   HELM_PUSH_ATTEMPTS  total attempts (default 5)
#   HELM_PUSH_BACKOFF   first wait in seconds, doubled after each failure (default 10)
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 <chart.tgz> <oci://registry/path>" >&2
  exit 2
fi
chart="$1"
remote="$2"
if [[ ! -f "${chart}" ]]; then
  echo "error: chart archive '${chart}' does not exist; run 'helm package' first" >&2
  exit 2
fi

attempts="${HELM_PUSH_ATTEMPTS:-5}"
wait_s="${HELM_PUSH_BACKOFF:-10}"

for ((n = 1; n <= attempts; n++)); do
  if helm push "${chart}" "${remote}"; then
    exit 0
  fi
  if ((n == attempts)); then
    echo "error: helm push of ${chart} to ${remote} failed ${attempts} times; giving up" >&2
    exit 1
  fi
  echo "helm push attempt ${n}/${attempts} failed; retrying the same archive in ${wait_s}s" >&2
  sleep "${wait_s}"
  wait_s=$((wait_s * 2))
done
