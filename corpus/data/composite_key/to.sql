-- pgmig:data sync public.tr
CREATE TABLE tr (lang text, term text, t text, PRIMARY KEY (lang, term));
INSERT INTO tr VALUES ('de', 'yes', 'ja'), ('fr', 'no', 'non');
