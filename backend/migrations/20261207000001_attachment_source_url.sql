-- A credit transfer attachment can be fetched from a link instead of
-- uploaded; the link is kept so the comparison can point at the original.
ALTER TABLE conversation_attachments ADD COLUMN source_url TEXT;
