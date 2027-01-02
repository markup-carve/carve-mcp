import { Client } from '@modelcontextprotocol/client';
import { StdioClientTransport } from '@modelcontextprotocol/client/stdio';
import { deepStrictEqual, ok } from 'node:assert';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const metadata=JSON.parse(execFileSync('cargo',['metadata','--manifest-path','rust/Cargo.toml','--format-version=1','--no-deps'],{encoding:'utf8'}));
const rust=`${process.env.CARGO_TARGET_DIR ?? metadata.target_directory}/debug/carve-mcp-rs`;
const roots=[mkdtempSync(join(tmpdir(),'carve-mcp-v2-ts-')),mkdtempSync(join(tmpdir(),'carve-mcp-v2-rs-'))];
for(const root of roots){
  mkdirSync(join(root,'docs'));
  writeFileSync(join(root,'index.crv'),'= Home\n\n[Guide](docs/guide.crv#Guide)\n');
  writeFileSync(join(root,'docs/guide.crv'),'= Guide\n\nBody.\n');
  writeFileSync(join(root,'docs/child.crv'),'Child text.\n');
  writeFileSync(join(root,'docs/summary-warning.crv'),'See [x][missing].\n');
  writeFileSync(join(root,'docs/notes.crv'),'Cost[^a] and[^a].\n\n= fn1\n\n[^a]: Tax.\n\n[1](guide.crv#fn1) [2](notes.crv#fn1-2) [3](notes.crv#fnref1-2) [4](notes.crv#a)\n');
  mkdirSync(join(root,'src'));
  writeFileSync(join(root,'src/server.js'),'// #region start\nexport const shown = 2;\n// #endregion\n');
}
const clean=(value)=>{
  if(Array.isArray(value))return value.map(clean);
  if(value&&typeof value==='object')return Object.fromEntries(Object.entries(value).sort(([a],[b])=>a.localeCompare(b)).map(([k,v])=>[k,clean(v)]));
  return value;
};
function normalized(value){
  const copy=structuredClone(value);
  if(copy?.versions?.engine) copy.versions.engine='<engine pin>';
  return clean(copy);
}
async function connect(command,args){const client=new Client({name:'rust-v2-conformance',version:'0.2'});
  await client.connect(new StdioClientTransport({command,args,stderr:'pipe'}));return client;}
async function call(client,name,args){const response=await client.callTool({name,arguments:args});
  const value=response.structuredContent??JSON.parse(response.content[0].text);
  return {isError:response.isError??false,value:normalized(value)};}
const typescript=await connect(process.execPath,['dist/index.js','--root',roots[0],'--allow-write']);
const native=await connect(rust,['--root',roots[1],'--allow-write']);
try {
  const tsTools=(await typescript.listTools()).tools.map(x=>x.name).sort();
  const rsTools=(await native.listTools()).tools.map(x=>x.name).sort();
  deepStrictEqual(rsTools,tsTools,'The Rust server must offer every TypeScript tool.');
  const source='= Title\n\nBody.\n';
  const parsed=(await call(typescript,'carve_parse',{source,positions:false})).value;
  const after=(await call(typescript,'carve_parse',{source:'= Changed\n\nBody.\n',positions:false})).value;
  const patch=(await call(typescript,'carve_create_ast_patch',{before:parsed,after})).value.operations;
  const reversible=(await call(typescript,'carve_create_reversible_ast_patch',{before:parsed,after})).value;
  const cases=[
    ['carve_lint_summary',{source:'<b>raw</b>\n'}],
    ['carve_lint_summary',{source:`= Title\n\n</#${'😀'.repeat(100)}>\n`}],
    ['carve_lint_summary',{source:'{{ chapter.crv }}\n'}],
    ['carve_lint',{source}],['carve_diagnose_and_fix',{source}],['carve_format',{source}],
    // Engine lint defaults may differ between releases; both servers follow the bundled catalog.
    ['carve_lint',{source:'= One\n\n## Two\n'}],
    ['carve_lint',{source:'= One\n\n## Two\n',rules:{'heading-marker-mixed':'on'}}],
    ['carve_lint',{source:'<b>raw</b>\n',rules:{'bare-html-tag':'off'}}],
    ['carve_lint',{source:'a\n',rules:{'unclosed-container-fence':'on'}}],
    ['carve_lint',{source:'a\n',rules:{'unclosed-container-fence':'on','destination-denied':'off'}}],
    ['carve_lint',{source:'a\n',rules:{['\u{FF5E}x']:'on',['\u{1F600}'.repeat(60)]:'on'}}],
    ['carve_lint',{source:'a\n',rules:{['\u{1F600}'.repeat(120)]:'on'}}],
    ...['html','markdown','plain','ansi'].map(target=>['carve_render',{source,target}]),
    ['carve_check_targets',{source,targets:['html','markdown','github','pdf']}],
    ['carve_parse',{source,positions:false}],
    ['carve_create_ast_patch',{before:parsed,after}],
    ['carve_apply_ast_patch',{ast:parsed,operations:patch}],
    ['carve_select_ast_nodes',{ast:parsed,selector:{kind:'node-type',value:'heading'}}],
    ['carve_get_block',{source,selector:{kind:'node-type',value:'paragraph'}}],
    ['carve_replace_source',{source,selector:{kind:'node-type',value:'paragraph'},text:'Changed.'}],
    ['carve_plan_ast_edit',{source,selector:{kind:'heading-id',value:'Title'},edit:{kind:'replace-text',text:'Changed'}}],
    ['carve_create_reversible_ast_patch',{before:parsed,after}],
    ['carve_apply_reversible_ast_patch',{source,patch:reversible}],
    ...['html','markdown','gfm','djot'].map(format=>['carve_import',{source:format==='html'?'<p>Hello</p>':'# Hello\n',format}]),
    ['carve_upgrade',{source:'# Hello\n'}],
    ['carve_render',{source:'{{ docs/child.crv }}\n',target:'html',includeRootIndex:0}],
    ['carve_render',{source:'{{ src/server.js @region:start @code:js }}\n',target:'html',includeRootIndex:0}],
    ['carve_parse',{source:'{{ docs/child.crv }}\n',includeRootIndex:0}],
    ['carve_lint',{source:'{{ docs/child.crv }}\n',includeRootIndex:0}],
    ['carve_lint_summary',{source:'{{ docs/child.crv }}\n',includeRootIndex:0}],
    ['carve_lint_summary',{source:'{{ docs/summary-warning.crv }}\n',includeRootIndex:0}],
    ['carve_workspace_info',{}],['carve_read_file',{rootIndex:0,path:'index.crv'}],
    ['carve_list_files',{rootIndex:0}],['carve_review_workspace',{rootIndex:0}],
    ['carve_reference_graph',{rootIndex:0}],['carve_prepare_edit',{rootIndex:0,path:'index.crv'}],
    ['carve_prepare_workspace_edits',{rootIndex:0}],
    ['carve_write_file',{rootIndex:0,path:'new.crv',content:'= New\n',dryRun:true}],
    ['carve_reviewed_edit',{rootIndex:0,path:'docs/guide.crv',selector:{kind:'node-type',value:'paragraph'},text:'Rewritten.'}],    ['carve_get_block',{source:'{#x}\nHello\n',selector:{kind:'id',value:'x'}}],
    ['carve_replace_source',{source:'{#cafe}\r\n= Café\r\n',selector:{kind:'id',value:'cafe'},text:'= Tea',includeSource:true}],
    ...['{#x}\n%% note\n= Café\n','{#x}\n%%%\nhidden\n%%%\n','{#x}\r\n%%é\r\n{.b}\r\n= Café\r\n','> {#x}\n> {.b}\n> %% note\n> = Café\n'].flatMap(source=>[
      ['carve_get_block',{source,selector:{kind:'id',value:'x'}}],
      ['carve_replace_source',{source,selector:{kind:'id',value:'x'},text:source.startsWith('>')?'> = Tea':'= Tea',includeSource:true}]]),
    ['carve_lint',{source:'\uFEFF![](a.jpg) 😀 ![](b.jpg)\n\n== é\n\n😀 ![](c.jpg)\n'}],
    ['carve_replace_source',{source:'a\n\nX',selector:{kind:'ast-path',value:'/children/0'},text:'😀',includeSource:true}],
    ['carve_replace_source',{source:'Hi\n',selector:{kind:'node-type',value:'paragraph'},text:'= Heading'}],
    ['carve_import',{source:'[b]bold[/b] [i]é[/i]',format:'bbcode'}],
    ...['html','markdown'].map(target=>['carve_render',{source:'= Hi\n',target,headingShift:2}]),
    ...['html','markdown'].map(target=>['carve_render',{source:'= Hi\n',target,profile:'minimal'}]),
    ['carve_render',{source:'{#a}\n= Hi',target:'markdown',sanitizeUrls:false,maxRenderLosses:0}],
    ['carve_render',{source:'{{ gone.crv }}',target:'html',includeRootIndex:0}],
    ['carve_render',{source:'``` img\n<svg xmlns="http://www.w3.org/2000/svg"><circle r="1"/></svg>\n```\n',target:'html',extensions:['imgFence']}],
    ...['numbered','author-date'].map(citationMode=>['carve_render',{source:':cite[doe]\n\n::: bibliography\n:: doe\nDoe, J. (2020). Book.\n:::\n',target:'html',extensions:['citations'],citationMode}]),
    ['carve_lint',{source:'= 🐜\r\n\r\n{{ docs/summary-warning.crv }}\r\n',includeRootIndex:0,sourcePath:'index.crv'}],
    ['carve_review_workspace',{rootIndex:0,strict:true}],
    ['carve_reviewed_edit',{rootIndex:0,path:'docs/guide.crv',selector:{kind:'node-type',value:'paragraph'},text:'[Hi][ref]\n\n[ref]: gone.md'}],
  ];
  // Source cannot hold a column without a width before one that has a width, so both tools refuse the edit.
  let failures=0;
  for(const [attribute,field] of [['widths="20,30"','width'],['aligns="left,right"','align']]){
    const table=`{${attribute}}\n|= A |= B |\n| 1 | 2 |\n`;
    const ast=(await call(typescript,'carve_parse',{source:table,positions:false})).value;
    const node=structuredClone(ast.children[0]);
    delete node.columns[0][field];
    const refused=[['carve_apply_ast_patch',{ast,operations:[{op:'remove',path:`/children/0/columns/0/${field}`}]}],
      ['carve_plan_ast_edit',{source:table,selector:{kind:'node-type',value:'table'},edit:{kind:'replace-node',node}}]];
    for(const [name,args] of refused){
      if(!(await call(native,name,args)).isError){failures++;console.error(`${name} must refuse an edit that loses a later column's ${field}.`);}
    }
    cases.push(...refused);
  }
  for(const [name,args] of cases){
    const [left,right]=await Promise.all([call(typescript,name,args),call(native,name,args)]);
    try{deepStrictEqual(right,left);}
    catch{failures++;console.error(`Mismatch ${name} ${JSON.stringify(args).slice(0,180)}\nTS ${JSON.stringify(left).slice(0,2600)}\nRS ${JSON.stringify(right).slice(0,2600)}`);}
  }
  const editArgs={rootIndex:0,path:'docs/guide.crv',selector:{kind:'node-type',value:'paragraph'},
    text:'Rewritten.',dryRun:false,
    expectedSha256:(await call(typescript,'carve_read_file',{rootIndex:0,path:'docs/guide.crv'})).value.sha256};
  const [tsEdit,rsEdit]=await Promise.all([call(typescript,'carve_reviewed_edit',editArgs),call(native,'carve_reviewed_edit',editArgs)]);
  const tsReceipt=tsEdit.value.undoReceipt,rsReceipt=rsEdit.value.undoReceipt;
  if(typeof tsReceipt==='string')tsEdit.value.undoReceipt='<signed receipt>';
  if(typeof rsReceipt==='string')rsEdit.value.undoReceipt='<signed receipt>';
  try{deepStrictEqual(rsEdit,tsEdit);}catch{failures++;console.error(`Reviewed edit mismatch\nTS ${JSON.stringify(tsEdit)}\nRS ${JSON.stringify(rsEdit)}`);}
  if(typeof tsReceipt==='string'&&typeof rsReceipt==='string') {
    const [tsUndo,rsUndo]=await Promise.all([call(typescript,'carve_undo_reviewed_edit',{receipt:tsReceipt}),call(native,'carve_undo_reviewed_edit',{receipt:rsReceipt})]);
    try{deepStrictEqual(rsUndo,tsUndo);}catch{failures++;console.error(`Reviewed undo mismatch\nTS ${JSON.stringify(tsUndo)}\nRS ${JSON.stringify(rsUndo)}`);}
  }else { failures++;console.error('A reviewed edit did not return a signed undo receipt.'); }
  for(const root of roots)writeFileSync(join(root,'docs/faulty.crv'),'= Faulty\n\n[missing](absent.crv)\n');
  const faultyArgs={rootIndex:0,path:'docs/faulty.crv',selector:{kind:'node-type',value:'paragraph'},
    text:'Repaired.',dryRun:false,
    expectedSha256:(await call(typescript,'carve_read_file',{rootIndex:0,path:'docs/faulty.crv'})).value.sha256};
  const [tsRepair,rsRepair]=await Promise.all([call(typescript,'carve_reviewed_edit',faultyArgs),call(native,'carve_reviewed_edit',faultyArgs)]);
  const originalTsReceipt=tsRepair.value.undoReceipt,originalRsReceipt=rsRepair.value.undoReceipt;
  if(typeof originalTsReceipt==='string')tsRepair.value.undoReceipt='<signed receipt>';
  if(typeof originalRsReceipt==='string')rsRepair.value.undoReceipt='<signed receipt>';
  try{deepStrictEqual(rsRepair,tsRepair);}catch{failures++;console.error(`Reviewed repair mismatch\nTS ${JSON.stringify(tsRepair)}\nRS ${JSON.stringify(rsRepair)}`);}
  if(typeof originalTsReceipt==='string'&&typeof originalRsReceipt==='string') {
    const [tsRestore,rsRestore]=await Promise.all([call(typescript,'carve_undo_reviewed_edit',{receipt:originalTsReceipt}),call(native,'carve_undo_reviewed_edit',{receipt:originalRsReceipt})]);
    try{deepStrictEqual(rsRestore,tsRestore);}catch{failures++;console.error(`Existing-error undo mismatch\nTS ${JSON.stringify(tsRestore)}\nRS ${JSON.stringify(rsRestore)}`);}
  }else { failures++;console.error('A reviewed repair did not return a signed undo receipt.'); }
  for(const root of roots){
    writeFileSync(join(root,'part.crv'),'first\nsecond\n');
    writeFileSync(join(root,'with-include.crv'),'{{ part.crv @lines:2-2 }}\n');
  }
  const includeEdit={rootIndex:0,path:'part.crv',selector:{kind:'node-type',value:'paragraph'},text:'first'};
  const [tsUnsafe,rsUnsafe]=await Promise.all([call(typescript,'carve_reviewed_edit',includeEdit),call(native,'carve_reviewed_edit',includeEdit)]);
  if(!tsUnsafe.isError||!rsUnsafe.isError){failures++;console.error(`Include-breaking edit must be refused: ${JSON.stringify({tsUnsafe,rsUnsafe})}`);}
  const [tsSafe,rsSafe]=await Promise.all([call(typescript,'carve_reviewed_edit',{...includeEdit,text:'first\nthird'}),call(native,'carve_reviewed_edit',{...includeEdit,text:'first\nthird'})]);
  try{deepStrictEqual(rsSafe,tsSafe);}catch{failures++;console.error(`Include-safe edit mismatch\nTS ${JSON.stringify(tsSafe)}\nRS ${JSON.stringify(rsSafe)}`);}
  ok(!failures,`${failures} Rust 0.2 tool comparisons differed.`);
  console.log(`${cases.length+6} Carve 0.2 tool calls and ${tsTools.length} tool names agree.`);
} finally {await Promise.all([typescript.close(),native.close()]);}
