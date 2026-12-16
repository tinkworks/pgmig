CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('ok');
CREATE FUNCTION app.f(m app.mood) RETURNS app.mood LANGUAGE sql AS 'SELECT m';
CREATE PROCEDURE app.p(a integer) LANGUAGE sql AS 'SELECT 1';
