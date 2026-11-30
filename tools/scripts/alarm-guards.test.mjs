// The synth-time guard on CloudWatch's 1024-character `AlarmDescription` limit
// (tasks 0204, 0288; `infra/src/lib/alarm-guards.ts`). CloudFormation accepts an
// over-long description and CloudWatch rejects it mid-deploy, so the guard is
// the only place the limit is caught before a deploy starts. Asserted here:
//
//   - an over-long description fails, naming the alarm and its length — in a
//     stack that is not ObservabilityStack, which is what 0288 widened;
//   - a description at exactly 1024 passes;
//   - a token-built description (`Fn::Join`) is refused, not counted as 0;
//   - a raw `CfnAlarm` and a `CfnCompositeAlarm` are measured, not only L2.
//
// It does NOT pin the call in `infra/src/lib/app.ts`: `createApp` imports the
// stacks as `./*.js`, which resolve only after an infra build (PR #435 review).
//
// The guard is TypeScript, loaded by Node's built-in type stripping.
//
// Run: npx nx test @rumblefish/stellar-prices-api-aws-cdk

import assert from 'node:assert/strict';
import { test } from 'node:test';

import * as cdk from 'aws-cdk-lib';
import * as cloudwatch from 'aws-cdk-lib/aws-cloudwatch';

import { assertAlarmDescriptionsFitCloudWatch } from '../../infra/src/lib/alarm-guards.ts';

const metric = new cloudwatch.Metric({ namespace: 'Test', metricName: 'm' });

/** An App with one stack, named like a non-Observability stack. */
function stack() {
  const app = new cdk.App();
  return { app, stack: new cdk.Stack(app, 'prices-production-EventBridge') };
}

function alarm(scope, id, alarmDescription) {
  return new cloudwatch.Alarm(scope, id, {
    alarmName: id,
    alarmDescription,
    metric,
    threshold: 1,
    evaluationPeriods: 1,
  });
}

test('an over-long description in any stack fails synth, naming the alarm and its length', () => {
  const { app, stack: s } = stack();
  alarm(s, 'worker-errors', 'x'.repeat(1025));
  assert.throws(
    () => assertAlarmDescriptionsFitCloudWatch(app),
    /exceed the 1024-character[\s\S]*worker-errors — 1025 chars/,
  );
});

test('a description of exactly 1024 characters passes', () => {
  const { app, stack: s } = stack();
  alarm(s, 'at-the-cap', 'x'.repeat(1024));
  alarm(s, 'no-description', undefined);
  assert.doesNotThrow(() => assertAlarmDescriptionsFitCloudWatch(app));
});

test('a token-built description is refused, not counted as zero', () => {
  const { app, stack: s } = stack();
  alarm(s, 'joined', cdk.Fn.join('', ['x', s.region]));
  assert.throws(
    () => assertAlarmDescriptionsFitCloudWatch(app),
    /not plain strings[\s\S]*joined/,
  );
});

test('a raw CfnAlarm and a composite alarm are measured too', () => {
  const raw = stack();
  new cloudwatch.CfnAlarm(raw.stack, 'Raw', {
    alarmName: 'raw-alarm',
    alarmDescription: 'x'.repeat(1025),
    comparisonOperator: 'GreaterThanOrEqualToThreshold',
    evaluationPeriods: 1,
    threshold: 1,
    metricName: 'm',
    namespace: 'Test',
    period: 60,
    statistic: 'Sum',
  });
  assert.throws(
    () => assertAlarmDescriptionsFitCloudWatch(raw.app),
    /raw-alarm — 1025 chars/,
  );

  const composite = stack();
  const child = alarm(composite.stack, 'child', 'ok');
  new cloudwatch.CompositeAlarm(composite.stack, 'Composite', {
    compositeAlarmName: 'composite-alarm',
    alarmDescription: 'x'.repeat(1025),
    alarmRule: cloudwatch.AlarmRule.fromAlarm(
      child,
      cloudwatch.AlarmState.ALARM,
    ),
  });
  assert.throws(
    () => assertAlarmDescriptionsFitCloudWatch(composite.app),
    /composite-alarm — 1025 chars/,
  );
});
