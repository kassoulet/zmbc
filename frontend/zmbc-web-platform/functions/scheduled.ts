import { sweepStaging, pruneD1, runReport } from '../lib/report';
import type { Env } from '../lib/media-base';

export async function scheduled(event: ScheduledEvent, env: Env, ctx: ExecutionContext): Promise<void> {
  const now = Math.floor(Date.now() / 1000);
  const wait = Promise.resolve()
    .then(() => sweepStaging(env, now))
    .catch((e) => console.error('staging sweep failed', e))
    .then(() => pruneD1(env, now))
    .catch((e) => console.error('D1 prune failed', e))
    .then(() => runReport(env, now, true))
    .catch((e) => console.error('report failed', e));
  
  return Promise.resolve().then(() => {});
}
