#!/usr/bin/env bash
# Applies the repository's GitHub settings: who can run CI, what CI may do,
# who approves releases, and how main is protected. Needs admin rights on
# the repository, through the GitHub CLI (`gh auth login`). Safe to re-run.
#
#   scripts/github-settings.sh [owner/repo]
set -euo pipefail

REPO="${1:-pango07/parachute}"
OWNER="${REPO%%/*}"
OWNER_ID="$(gh api "users/$OWNER" --jq .id)"
api() { gh api --silent "$@"; }

echo "CI: a fork's pull request waits for approval before it runs."
api -X PUT "repos/$REPO/actions/permissions/fork-pr-contributor-approval" -f approval_policy=all_external_contributors

echo "CI: the token is read-only and cannot approve pull requests."
api -X PUT "repos/$REPO/actions/permissions/workflow" -f default_workflow_permissions=read -F can_approve_pull_request_reviews=false

echo "CI: only GitHub's own actions and the three the workflows use may run."
api -X PUT "repos/$REPO/actions/permissions" -F enabled=true -f allowed_actions=selected
api -X PUT "repos/$REPO/actions/permissions/selected-actions" --input - <<'EOF'
{"github_owned_allowed": true, "verified_allowed": false,
 "patterns_allowed": ["dtolnay/rust-toolchain@*", "Swatinem/rust-cache@*", "pnpm/action-setup@*"]}
EOF

echo "Releases: the release environment waits for $OWNER's approval, from main or a v* tag only."
api -X PUT "repos/$REPO/environments/release" --input - <<EOF
{"wait_timer": 0, "prevent_self_review": false,
 "reviewers": [{"type": "User", "id": $OWNER_ID}],
 "deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}
EOF
existing="$(gh api "repos/$REPO/environments/release/deployment-branch-policies" --jq '[.branch_policies[] | .type + ":" + .name] | join(" ")')"
for policy in tag:v\* branch:main; do
  case " $existing " in
    *" $policy "*) ;;
    *) api -X POST "repos/$REPO/environments/release/deployment-branch-policies" -f type="${policy%%:*}" -f name="${policy#*:}" ;;
  esac
done

echo "main: changes arrive by reviewed pull request with CI passing; admins may push directly."
ruleset="$(gh api "repos/$REPO/rulesets" --jq '.[] | select(.name == "main") | .id')"
method=POST path="repos/$REPO/rulesets"
[ -n "$ruleset" ] && method=PUT path="repos/$REPO/rulesets/$ruleset"
api -X "$method" "$path" --input - <<'EOF'
{"name": "main", "target": "branch", "enforcement": "active",
 "conditions": {"ref_name": {"include": ["~DEFAULT_BRANCH"], "exclude": []}},
 "bypass_actors": [{"actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always"}],
 "rules": [
   {"type": "deletion"},
   {"type": "non_fast_forward"},
   {"type": "pull_request", "parameters": {
     "required_approving_review_count": 1, "dismiss_stale_reviews_on_push": true,
     "require_code_owner_review": true, "require_last_push_approval": true,
     "required_review_thread_resolution": true}},
   {"type": "required_status_checks", "parameters": {
     "strict_required_status_checks_policy": false,
     "required_status_checks": [{"context": "App"}, {"context": "Site"}]}}
 ]}
EOF

echo "Security: secret scanning with push protection, and Dependabot alerts and fixes."
api -X PATCH "repos/$REPO" --input - <<'EOF'
{"delete_branch_on_merge": true,
 "security_and_analysis": {"secret_scanning": {"status": "enabled"},
                           "secret_scanning_push_protection": {"status": "enabled"}}}
EOF
api -X PUT "repos/$REPO/vulnerability-alerts"
api -X PUT "repos/$REPO/automated-security-fixes"
api -X PUT "repos/$REPO/private-vulnerability-reporting"

echo "Done."
