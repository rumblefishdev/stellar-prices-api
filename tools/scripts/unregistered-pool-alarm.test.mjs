// The shape of `prices-<env>-ledger-processor-unregistered-pool` (tasks 0291,
// 0345; `infra/src/lib/unregistered-pool-alarm.ts`). Asserted on the
// synthesized template:
//
//   - hourly Sum, ALARM on 1 of 24 periods, missing = NOT_BREACHING: it holds
//     ALARM while drops continue and clears after 24 clean hours. Before 0345 it
//     was 5 minutes, 1 of 1, and went OK between bursts while the pool was
//     still unregistered (68 ALARM + 67 OK in 30 days);
//   - the description names both fixes (factory discovery and STATIC_POOLS)
//     and fits CloudWatch's 1024-character limit.
//
// The module is TypeScript, loaded by Node's built-in type stripping.
//
// Run: npx nx test @rumblefish/stellar-prices-api-aws-cdk

import assert from 'node:assert/strict';
import { test } from 'node:test';

import * as cdk from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';

import {
  UNREGISTERED_POOL_ALARM_DESCRIPTION,
  createUnregisteredPoolAlarm,
} from '../../infra/src/lib/unregistered-pool-alarm.ts';

function synth() {
  const app = new cdk.App();
  const stack = new cdk.Stack(app, 'prices-production-Observability');
  createUnregisteredPoolAlarm(stack, 'production');
  return Template.fromStack(stack);
}

test('it holds ALARM for 24 hours after the last drop, then clears', () => {
  synth().hasResourceProperties('AWS::CloudWatch::Alarm', {
    AlarmName: 'prices-production-ledger-processor-unregistered-pool',
    Namespace: 'Prices/Ingest',
    MetricName: 'UnregisteredPoolEvents',
    Dimensions: [{ Name: 'Environment', Value: 'production' }],
    Statistic: 'Sum',
    Period: 3600,
    EvaluationPeriods: 24,
    DatapointsToAlarm: 1,
    Threshold: 1,
    ComparisonOperator: 'GreaterThanOrEqualToThreshold',
    TreatMissingData: 'notBreaching',
  });
});

test('its description names both fixes and fits the 1024-character limit', () => {
  const d = UNREGISTERED_POOL_ALARM_DESCRIPTION;
  assert.ok(d.length <= 1024, `${d.length} chars`);
  for (const needle of [
    '--discover-pools',
    'STATIC_POOLS',
    'Comet',
    'Curve',
    '24 clean hours',
  ]) {
    assert.ok(d.includes(needle), `description lacks ${needle}`);
  }
  synth().hasResourceProperties('AWS::CloudWatch::Alarm', {
    AlarmDescription: d,
  });
});
