#!/usr/bin/env bash
# Read-only: report API request usage of a self-service key (discord-<id>-key)
# on the production stage. Usage: usage.sh <discord-id> [start YYYY-MM-DD] [end YYYY-MM-DD]
# Needs AWS_PROFILE exported beforehand; never prints key values.
set -euo pipefail

ID=${1:?usage: usage.sh <discord-id> [start] [end]}
END=${3:-$(date -u +%F)}
START=${2:-$(date -u -d "$END -30 days" +%F)}
export AWS_REGION=${AWS_REGION:-eu-central-1}

ACCOUNT=$(aws sts get-caller-identity --query Account --output text)
if [ "$ACCOUNT" != "750702271865" ]; then
  echo "Wrong account: $ACCOUNT (expected 750702271865). Stopping." >&2; exit 2
fi

API_ID=$(aws ssm get-parameter --name /prices/production/api-gateway-id --query Parameter.Value --output text)
echo "Discord id: $ID   window: $START .. $END (inclusive, UTC days)   api: $API_ID"

RECORDS=$(aws apigateway get-api-keys --name-query "discord-$ID-key" \
  --query "items[?name=='discord-$ID-key'].[id,enabled,createdDate]" --output text)
if [ -z "$RECORDS" ]; then
  echo "No discord-$ID-key record: the user has never signed in to the portal."; exit 0
fi

while read -r K ENABLED CREATED; do
  echo
  echo "== key $K  enabled=$ENABLED  created=$CREATED"
  PLAN=$(aws apigateway get-usage-plans --key-id "$K" \
    --query "items[?apiStages[?apiId=='${API_ID}' && stage=='production']].[id,name,quota.limit,quota.period]" \
    --output text)
  if [ -z "$PLAN" ]; then echo "   on no plan of our stage: no usage to read"; continue; fi
  if [ "$(printf '%s\n' "$PLAN" | wc -l)" -gt 1 ]; then
    echo "   WARNING: on more than one plan of our stage:"; printf '   %s\n' "$PLAN"
  fi
  while read -r PID PNAME QLIMIT QPERIOD; do
    echo "   plan $PID $PNAME (quota $QLIMIT/$QPERIOD)"
    aws apigateway get-usage --usage-plan-id "$PID" --key-id "$K" \
      --start-date "$START" --end-date "$END" --output json |
    python3 -c '
import json, sys, datetime
start = datetime.date.fromisoformat(sys.argv[1])
days = json.load(sys.stdin)["items"]
rows = next(iter(days.values()), [])
if not rows:
    print("   no requests in the window"); sys.exit()
total = sum(used for used, _ in rows)
print(f"   total requests: {total}   quota remaining on last day: {rows[-1][1]}")
for i, (used, remaining) in enumerate(rows):
    if used:
        print(f"     {start + datetime.timedelta(days=i)}  {used:>8}  (remaining {remaining})")
' "$START"
  done <<< "$PLAN"
done <<< "$RECORDS"
