// zmbc-worker TypeScript entry point
// Cloudflare Worker with Hono router

import { Hono } from 'hono';
import { Env } from './utils';

import { getCatalog } from './catalog';
import { presignUpload } from './presign';
import { uploadComplete } from './upload_complete';
import { updateMetadata } from './update_metadata';
import { register, login, logout } from './login';
import { 
  adminCheck, 
  listUsers, 
  toggleAdmin, 
  listVideos, 
  updateVideoVisibility, 
  deleteVideo, 
  adminStats 
} from './admin';
import { processUpload } from './process';

const app = new Hono<{ Bindings: Env }>();

// Health check
app.get('/', (c) => c.text('zmbc-worker TypeScript up'));
app.get('/health', (c) => c.text('ok'));

// Public catalog API
app.get('/api/catalog', async (c) => getCatalog(c.req.raw, c.env));

// Auth endpoints
app.post('/api/auth/register', async (c) => register(c.req.raw, c.env));
app.post('/api/auth/login', async (c) => login(c.req.raw, c.env));
app.post('/api/auth/logout', async (c) => logout(c.req.raw, c.env));

// Upload endpoints (JWT-gated)
app.post('/api/presign-upload', async (c) => presignUpload(c.req.raw, c.env));
app.post('/api/upload-complete', async (c) => uploadComplete(c.req.raw, c.env));
app.patch('/api/catalog/:key', async (c) => updateMetadata(c.req.raw, c.env, c.req.param()));

// Legacy processing endpoint
app.post('/api/process', async (c) => processUpload(c.req.raw, c.env));

// Admin endpoints (JWT + admin claim)
app.get('/api/admin/check', async (c) => adminCheck(c.req.raw, c.env));
app.get('/api/admin/users', async (c) => listUsers(c.req.raw, c.env));
app.patch('/api/admin/users/:id', async (c) => toggleAdmin(c.req.raw, c.env, c.req.param()));
app.get('/api/admin/videos', async (c) => listVideos(c.req.raw, c.env));
app.patch('/api/admin/videos/:key/visibility', async (c) => updateVideoVisibility(c.req.raw, c.env, c.req.param()));
app.delete('/api/admin/videos/:key', async (c) => deleteVideo(c.req.raw, c.env, c.req.param()));
app.get('/api/admin/stats', async (c) => adminStats(c.req.raw, c.env));

export default app;