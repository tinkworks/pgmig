CREATE FUNCTION public.series(n integer) RETURNS SETOF integer LANGUAGE sql ROWS 10 AS 'SELECT n';
