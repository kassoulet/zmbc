// TypeScript type declarations for Cloudflare Worker bindings
/// <reference types="@cloudflare/workers-types" />

declare module '@cloudflare/workers-types' {
  interface D1Database {
    prepare(query: string): D1PreparedStatement;
    dump(): Promise<ArrayBuffer>;
    batch<T = unknown>(statements: D1PreparedStatement[]): Promise<D1Result<T>[]>;
    exec(query: string): Promise<D1ExecResult>;
  }

  interface D1PreparedStatement {
    bind(...values: unknown[]): D1PreparedStatement;
    bindRefs(...values: D1Type[]): D1PreparedStatement;
    first<T = unknown>(colName?: string): Promise<T | null>;
    all<T = unknown>(): Promise<D1Result<T>>;
    run(): Promise<D1Result<unknown>>;
    raw<T = unknown>(): Promise<T[]>;
  }

  interface D1Result<T = unknown> {
    results: T[];
    success: boolean;
    error?: string;
    meta: {
      served_by: string;
      duration: number;
      changes: number;
      last_row_id: number;
      changed_db: boolean;
      rows_read: number;
      rows_written: number;
    };
  }

  interface D1ExecResult {
    count: number;
    duration: number;
  }

  type D1Type = 
    | string 
    | number 
    | boolean 
    | null 
    | ArrayBuffer 
    | ArrayBufferView;

  interface R2Bucket {
    get(key: string, options?: R2GetOptions): Promise<R2Object | null>;
    put(key: string, value: R2PutValue, options?: R2PutOptions): Promise<R2Object>;
    delete(key: string): Promise<void>;
    list(options?: R2ListOptions): Promise<R2Objects>;
    createMultipartUpload(key: string, options?: R2MultipartOptions): Promise<R2MultipartUpload>;
    resumeMultipartUpload(key: string, uploadId: string): Promise<R2MultipartUpload>;
  }

  interface R2Object {
    key: string;
    version: string;
    size: number;
    etag: string;
    httpEtag: string;
    uploaded: Date;
    httpMetadata: R2HTTPMetadata;
    customMetadata: Record<string, string>;
    range?: R2Range;
    checksums: R2Checksums;
    writeHttpMetadata(headers: Headers): void;
    body: ReadableStream<Uint8Array> | null;
    bodyUsed: boolean;
    arrayBuffer(): Promise<ArrayBuffer>;
    blob(): Promise<Blob>;
    text(): Promise<string>;
    json<T>(): Promise<T>;
  }

  interface R2GetOptions {
    onlyIf?: R2Conditional;
    range?: R2Range;
  }

  interface R2PutOptions {
    onlyIf?: R2Conditional;
    httpMetadata?: R2HTTPMetadata;
    customMetadata?: Record<string, string>;
  }

  interface R2Conditional {
    etagMatches?: string;
    etagDoesNotMatch?: string;
    uploadedBefore?: Date;
    uploadedAfter?: Date;
  }

  interface R2Range {
    offset: number;
    length?: number;
    suffix?: number;
  }

  interface R2HTTPMetadata {
    contentType?: string;
    contentLanguage?: string;
    contentEncoding?: string;
    contentDisposition?: string;
    cacheControl?: string;
    cacheExpiry?: Date;
  }

  interface R2Checksums {
    md5?: ArrayBuffer;
    sha1?: ArrayBuffer;
    sha256?: ArrayBuffer;
    sha384?: ArrayBuffer;
    sha512?: ArrayBuffer;
  }

  interface R2ListOptions {
    prefix?: string;
    delimiter?: string;
    cursor?: string;
    maxKeys?: number;
    startAfter?: string;
    include?: R2ListOptionsInclude[];
  }

  type R2ListOptionsInclude = 'httpMetadata' | 'customMetadata' | 'checksums' | 'versions';

  interface R2Objects {
    objects: R2Object[];
    truncated: boolean;
    cursor?: string;
    delimitedPrefixes?: string[];
  }

  interface R2MultipartUpload {
    key: string;
    uploadId: string;
    uploadPart(partNumber: number, value: R2PutValue): Promise<R2UploadedPart>;
    abort(): Promise<void>;
    complete(parts: R2UploadedPart[]): Promise<R2Object>;
  }

  interface R2UploadedPart {
    partNumber: number;
    etag: string;
  }

  interface R2MultipartOptions {
    httpMetadata?: R2HTTPMetadata;
    customMetadata?: Record<string, string>;
  }

  type R2PutValue = string | ArrayBuffer | ArrayBufferView | ReadableStream<Uint8Array> | Blob | FormData;
}

interface Env {
  ZMBC_BUCKET: R2Bucket;
  ZMBC_D1: D1Database;
  JWT_SECRET: string;
  R2_ACCESS_KEY_ID: string;
  R2_SECRET_ACCESS_KEY: string;
  R2_REGION: string;
  R2_ENDPOINT: string;
  R2_PREFIX: string;
  DEV_ORIGIN: string;
}