// The box's metrics user (task 0367, step 1c; `infra/src/lib/ingest-metrics.ts`),
// asserted on the synthesized template: `PutMetricData` on `Prices/Ingest`, from
// the box's address, and nothing else, and no access key in the template.
//
// The module is TypeScript, loaded by Node's built-in type stripping.
//
// Run: npx nx test @rumblefish/stellar-prices-api-aws-cdk

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import * as cdk from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';

import {
  INGEST_METRICS_NAMESPACE,
  createBoxMetricsUser,
  publishIngestMetrics,
} from '../../infra/src/lib/ingest-metrics.ts';

function resources() {
  const stack = new cdk.Stack(new cdk.App(), 'Prices-production-Compute');
  createBoxMetricsUser(stack, 'production', '192.0.2.1');
  return Object.values(Template.fromStack(stack).toJSON().Resources);
}

test('the user holds one inline statement and no key, login or managed policy', () => {
  const [user, policy, ...rest] = resources();
  assert.deepEqual(rest, [], 'nothing but the user and its policy');
  assert.equal(user.Type, 'AWS::IAM::User');
  assert.deepEqual(user.Properties, {
    UserName: 'prices-production-ledger-processor-box',
  });
  assert.equal(policy.Type, 'AWS::IAM::Policy');
  assert.deepEqual(policy.Properties.PolicyDocument.Statement, [
    {
      Sid: 'PublishIngestMetrics',
      Effect: 'Allow',
      Action: 'cloudwatch:PutMetricData',
      Resource: '*',
      Condition: {
        StringEquals: { 'cloudwatch:namespace': 'Prices/Ingest' },
        IpAddress: { 'aws:SourceIp': '192.0.2.1/32' },
      },
    },
  ]);
});

test("the Lambda's grant names no address: it has no fixed one", () => {
  assert.deepEqual(publishIngestMetrics().toStatementJson().Condition, {
    StringEquals: { 'cloudwatch:namespace': 'Prices/Ingest' },
  });
});

test('the namespace is the one the processor publishes to', () => {
  const metrics = readFileSync(
    new URL(
      '../../packages/prices-ledger-processor/src/metrics.rs',
      import.meta.url,
    ),
    'utf8',
  );
  const [, namespace] = metrics.match(
    /pub const METRIC_NAMESPACE: &str = "([^"]+)";/,
  );
  assert.equal(INGEST_METRICS_NAMESPACE, namespace);
});
