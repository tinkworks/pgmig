CREATE SCHEMA app;
CREATE TYPE public.e2 AS ENUM ('cyan', 'green');
CREATE DOMAIN public.shade AS public.e2;
CREATE TABLE app.t21 (c14 public.e2 DEFAULT 'cyan', many public.e2[], shade public.shade, label text);
