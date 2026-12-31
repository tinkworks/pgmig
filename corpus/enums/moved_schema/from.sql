CREATE SCHEMA app;
CREATE TYPE app.e2 AS ENUM ('cyan', 'green');
CREATE DOMAIN app.shade AS app.e2;
CREATE TABLE app.t21 (c14 app.e2 DEFAULT 'cyan', many app.e2[], shade app.shade, label app.e2);
INSERT INTO app.t21 VALUES ('green', '{cyan,green}', 'cyan', 'green'), (NULL, NULL, NULL, NULL);
