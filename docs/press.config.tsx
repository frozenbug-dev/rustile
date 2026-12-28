import { defineDocs } from 'fumadocs-mdx/macro'
import { createPress } from 'fumapress'
import { metaSchema, pageSchema } from 'fumapress/schema'

const docs = defineDocs({
  dir: 'content',
  docs: { schema: pageSchema },
  meta: { schema: metaSchema },
})

export default createPress(docs.toFumadocsSource()).config({
  site: { name: 'rustile', baseUrl: process.env.DOCS_BASE_URL },
})
