import * as iam from 'aws-cdk-lib/aws-iam';
import type { Construct } from 'constructs';

// Task 0367, step 1c: who may publish the ledger processor's metrics. No local
// imports, so `tools/scripts/ingest-metrics.test.mjs` can load this file
// directly (the stacks import `./*.js`, which resolve only after an infra
// build).

/**
 * MUST equal `METRIC_NAMESPACE` in
 * packages/prices-ledger-processor/src/metrics.rs: a mismatch makes every
 * publish fail with AccessDenied and nothing fails loudly (task 0125). The
 * test compares the two.
 */
export const INGEST_METRICS_NAMESPACE = 'Prices/Ingest';

/**
 * `PutMetricData` on the one namespace: the Lambda's grant, and the base of the
 * box user's. The action has no resource-level scoping, so the condition is the
 * scope.
 */
export function publishIngestMetrics(): iam.PolicyStatement {
  return new iam.PolicyStatement({
    sid: 'PublishIngestMetrics',
    actions: ['cloudwatch:PutMetricData'],
    resources: ['*'],
    conditions: {
      StringEquals: { 'cloudwatch:namespace': INGEST_METRICS_NAMESPACE },
    },
  });
}

/**
 * The identity of the processor's service on ch-prod-01, which has no role to
 * assume. It publishes metrics and can do nothing else, and only from the box's
 * own address (`boxIp`, one IPv4): its key does not expire, so a copy of it must
 * be worth nothing elsewhere.
 *
 * No access key here: an operator makes it by hand (`infra/README.md` § The
 * box's metrics user), so no template and no stack output ever holds one.
 */
export function createBoxMetricsUser(
  scope: Construct,
  envName: string,
  boxIp: string,
): iam.User {
  const user = new iam.User(scope, 'BoxMetricsUser', {
    userName: `prices-${envName}-ledger-processor-box`,
  });
  const fromBox = publishIngestMetrics();
  fromBox.addCondition('IpAddress', { 'aws:SourceIp': `${boxIp}/32` });
  user.addToPolicy(fromBox);
  return user;
}
