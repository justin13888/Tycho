#!/bin/sh
# Renders the example with every optional component and validates the result.
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -R deploy "$work/"
sed -i 's|# - ../components|- ../components|' "$work/deploy/example/kustomization.yaml"
kustomize build "$work/deploy/example" > "$work/all.yaml"
kubeconform -strict -summary \
  -schema-location default \
  -schema-location 'https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json' \
  "$work/all.yaml"
