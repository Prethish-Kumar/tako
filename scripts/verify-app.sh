#!/bin/zsh
# Drives the real app (offscreen) through the whole flow on a throwaway repo:
# add project → prompt from Home → worktree + omp edits files → stage + commit via the
# source-control panel. Output: target/verify-app.log (and a final frame, target/verify-app.png).
#
# Pull requests too, on a GitHub repo you own and don't mind a test PR on:
#   TAKO_E2E_GH_REPO=you/scratch-repo scripts/verify-app.sh
cd "${0:A:h}/.." || exit 1
LOG=target/verify-app.log
mkdir -p target
cargo build -q 2>&1 | grep -E "^error" -A8 | head -40
T=$(mktemp -d /tmp/tako-app-e2e.XXXXXX)
if [[ -n "$TAKO_E2E_GH_REPO" ]]; then
  D=$T/${TAKO_E2E_GH_REPO:t}
  gh repo clone "$TAKO_E2E_GH_REPO" "$D" -- -q || exit 1
  FINAL="gitop:pr:Edit through tako (test PR — safe to close)"
else
  D=$T/demo-app
  mkdir -p $D && git -C $D init -q -b main && printf 'Demo\n' > $D/README.md \
    && git -C $D add -A && git -C $D -c user.name=Tako -c user.email=tako@localhost commit -qm init
  FINAL="gitop:commit:Edit through tako"
fi
PROMPT="Create a file named hello.txt containing exactly the line: hello from tako. Then append the line 'Edited through tako' to README.md. Do not touch other files and do not commit."
ACT="addproject:$D;wait:2000;agentdump:added;send:$PROMPT;untilidle:300000;agentdump:after-agent;gitop:stageall;untilidle:30000;agentdump:staged;$FINAL;untilidle:120000;agentdump:after-git"
{
  echo "== $(date) repo=$D"
  TAKO_SNAP="$PWD/target/verify-app.png" TAKO_VIEW=home TAKO_ACT="$ACT" TAKO_SNAP_MS=800 ./target/debug/tako 2>&1 | grep -E "AGENT|^  |panic|error|snap"
  echo "== independent git check"
  BR=$(git -C $D for-each-ref --format='%(refname:short)' refs/heads | grep -v '^main$' | head -1)
  echo "branch: $BR"
  git -C $D log --oneline -2 "$BR"
  echo "hello.txt on branch: $(git -C $D show "$BR:hello.txt" 2>&1)"
  git -C $D show "$BR:README.md" | grep -q 'Edited through tako' && echo "README edit on branch: yes" || echo "README edit on branch: NO"
  [[ -e $D/hello.txt ]] && echo "main checkout touched: YES (bad)" || echo "main checkout untouched: yes"
  if git -C $D log --oneline "$BR" | grep -q 'Edit through tako' && git -C $D show "$BR:hello.txt" 2>/dev/null | grep -q 'hello from tako'; then
    echo "APP END TO END: PASS"
  else
    echo "APP END TO END: FAIL"
  fi
  WT=$(git -C $D worktree list --porcelain | awk '/^worktree /{print $2}' | grep -v "^$D\$" | head -1)
  [[ -n "$WT" ]] && git -C $D worktree remove --force "$WT" && echo "removed worktree $WT"
} > $LOG 2>&1
tail -n 12 $LOG
