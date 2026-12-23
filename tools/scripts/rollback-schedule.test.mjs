// The rollback's schedule (task 0367, step 1e; `infra/src/lib/rollback-schedule.ts`),
// asserted on the synthesized template: disabled, sending the one input the
// ledger processor's handler starts a run on, and leaving nothing queued that
// could start the Lambda after it is disabled again.
//
// Run: npx nx test @rumblefish/stellar-prices-api-aws-cdk

import assert from 'node:assert/strict';
import { test } from 'node:test';

import * as cdk from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';
import * as lambda from 'aws-cdk-lib/aws-lambda';

import { createRollbackSchedule } from '../../infra/src/lib/rollback-schedule.ts';

function one(type) {
  const stack = new cdk.Stack(new cdk.App(), 'Prices-production-Compute');
  const fn = new lambda.Function(stack, 'Fn', {
    runtime: lambda.Runtime.NODEJS_LATEST, // any that takes inline code
    handler: 'index.handler',
    code: lambda.Code.fromInline('-'),
  });
  createRollbackSchedule(stack, 'production', fn);
  const found = Object.values(Template.fromStack(stack).findResources(type));
  assert.equal(found.length, 1, type);
  return found[0].Properties;
}

test('the rule is disabled and sends one empty record a minute', () => {
  const rule = one('AWS::Events::Rule');
  assert.equal(rule.Name, 'prices-production-ledger-processor-rollback');
  assert.equal(rule.State, 'DISABLED');
  assert.equal(rule.ScheduleExpression, 'rate(1 minute)');
  assert.equal(rule.Targets.length, 1);
  assert.equal(rule.Targets[0].Input, '{"Records":[{}]}');
});

test('no start outlives the rule by more than a minute', () => {
  assert.deepEqual(one('AWS::Events::Rule').Targets[0].RetryPolicy, {
    MaximumEventAgeInSeconds: 60,
    MaximumRetryAttempts: 0,
  });
  const invoke = one('AWS::Lambda::EventInvokeConfig');
  assert.equal(invoke.MaximumEventAgeInSeconds, 60);
  assert.equal(invoke.MaximumRetryAttempts, 0);
});
