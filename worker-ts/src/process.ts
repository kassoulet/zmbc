// POST /api/process — legacy full processing pipeline (R2 → validate → sheets → D1)
//
// This is the legacy endpoint used by the encode farm. It's kept for backwards
// compatibility but the new flow uses presign-upload + upload-complete.

import { Env, jsonResponse } from './utils';
import { verifyJWT, verifyCSRF } from './auth';

export async function processUpload(req: Request, env: Env): Promise<Response> {
  // Verify JWT
  const authHeader = req.headers.get('Authorization');
  if (!authHeader) {
    return jsonResponse(401, { error: 'header error' });
  }
  
  const token = authHeader.startsWith('Bearer ') ? authHeader.slice(7) : null;
  if (!token) {
    return jsonResponse(401, { error: 'missing bearer token' });
  }
  
  const payload = await verifyJWT(env, token);
  if (!payload) {
    return jsonResponse(401, { error: 'invalid or expired token' });
  }

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch (e) {
    return jsonResponse(403, { error: 'CSRF verification failed', detail: String(e) });
  }

  // This is a legacy endpoint - return not implemented
  // The new flow uses /api/presign-upload + /api/upload-complete
  return jsonResponse(501, { 
    error: 'legacy endpoint deprecated',
    message: 'Use /api/presign-upload and /api/upload-complete instead'
  });
}