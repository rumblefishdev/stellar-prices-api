// The two alarms on the ledger processor's own metrics (task 0367, step 1e;
// `infra/src/lib/ingestion-alarms.ts`), asserted on the synthesized template:
// their shape, that both notify, and that they read metrics the processor sends.
// A wrong name would be silent on `lake-fallback` and page for ever on
// `ingestion-stall`.
//
// Run: npx nx test @rumblefish/stellar-prices-api-aws-cdk

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import * as cdk from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';

import { createIngestionAlarms } from '../../infra/src/lib/ingestion-alarms.ts';

const TOPIC = 'arn:aws:sns:eu-central-1:111111111111:ops';
const stack = new cdk.Stack(new cdk.App(), 'Prices-production-Observability');
createIngestionAlarms(stack, 'production', {
  bind: () => ({ alarmActionArn: TOPIC }),
});
const alarms = Object.fromEntries(
  Object.values(
    Template.fromStack(stack).findResources('AWS::CloudWatch::Alarm'),
  ).map(({ Properties: { AlarmDescription, ...p } }) => [p.AlarmName, p]),
);

const common = {
  Namespace: 'Prices/Ingest',
  Dimensions: [{ Name: 'Environment', Value: 'production' }],
  EvaluationPeriods: 3,
  AlarmActions: [TOPIC],
  OKActions: [TOPIC],
};

test('both alarms, and what makes each fire', () => {
  assert.deepEqual(alarms, {
    'prices-production-ingestion-stall': {
      ...common,
      AlarmName: 'prices-production-ingestion-stall',
      MetricName: 'IngestionLagSeconds',
      Statistic: 'Maximum',
      Period: 60,
      Threshold: 60,
      ComparisonOperator: 'GreaterThanThreshold',
      TreatMissingData: 'breaching',
    },
    'prices-production-lake-fallback': {
      ...common,
      AlarmName: 'prices-production-lake-fallback',
      MetricName: 'LakeFallbackReads',
      Statistic: 'Sum',
      Period: 300,
      Threshold: 10,
      ComparisonOperator: 'GreaterThanOrEqualToThreshold',
      TreatMissingData: 'notBreaching',
    },
  });
});

test('the processor sends these metrics, under these names', () => {
  const source = readFileSync(
    new URL(
      '../../packages/prices-ledger-processor/src/metrics.rs',
      import.meta.url,
    ),
    'utf8',
  );
  for (const { Namespace, MetricName } of Object.values(alarms)) {
    for (const name of [Namespace, MetricName]) {
      assert.ok(source.includes(`: &str = "${name}";`), name);
    }
  }
});
