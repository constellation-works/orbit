/** Workspace Automation. Refreshes are observational; only explicit actions write. */
window.OrbitAutomation = ({el, ui, tool, open, current}) => {
  let scope='routines', offset=0, next=null, revision=0, fresh=false, busy=false, selected=null, items=[], confirmation=null;
  const uncertain=new Map();
  const scopes={routines:['Routines','routine'],auto_tasks:['Auto-tasks','auto_task'],jobs:['Jobs','job']};
  const writeTool={routines:'orbit_routine_control',auto_tasks:'orbit_auto_task',jobs:'orbit_pipeline_invoke'};
  // An unreplaced marker is the static fixture, which still calls every tool.
  const sessionTools=(()=>{
    const node=document.getElementById('orbit-session-tools');
    const text=String(node&&node.textContent||'').trim();
    if(!text||text.startsWith('/*'))return null;
    try{const value=JSON.parse(text);return value&&typeof value==='object'&&!Array.isArray(value)?value:null;}catch{return null;}
  })();
  const toolReady=name=>sessionTools==null||sessionTools[name]===true;
  const gapMessage=which=>which==='auto_tasks'?'Auto-tasks need the automation toolset. Add it and reopen this panel.':which==='jobs-read'?'Jobs need the runs toolset. Add it and reopen this panel.':which==='jobs-write'?'Run job needs the pipelines toolset. Add it and reopen this panel.':which==='routines'?'Routines need the routines toolset. Add it and reopen this panel.':'This action is not in this session. Add its toolset and reopen this panel.';
  const feedback=text=>{el('automation-feedback').textContent=text;};
  const key=()=>`${current()}|${scope}`;
  const schedule=value=>value?.every_minutes?`Every ${value.every_minutes} minutes`:value?.deliveries_landed?'After verified deliveries':value?.state?'When state matches':value?.condition?'When condition matches':value?.cron?`Cron · ${value.cron}`:'On demand';
  function button(text,run,focusKey){const b=ui.node('button',text);b.type='button';if(focusKey)b.dataset.automationAction=focusKey;b.disabled=!fresh||busy||uncertain.has(key());b.addEventListener('click',run);return b;}
  function reset(){
    revision++;fresh=false;items=[];selected=null;confirmation=null;offset=0;next=null;
    el('automation-list').replaceChildren();el('automation-detail').replaceChildren();
    el('automation-notes').textContent='';el('automation-page').textContent='';
    el('automation-previous').disabled=el('automation-next').disabled=true;
    feedback(uncertain.get(key())||'');
  }
  function showGap(message){
    fresh=false;items=[];selected=null;confirmation=null;next=null;
    el('automation-list').replaceChildren(ui.node('p',message,'empty-state'));
    el('automation-detail').replaceChildren();
    el('automation-notes').textContent='';
    el('automation-page').textContent='';
    el('automation-previous').disabled=el('automation-next').disabled=true;
    feedback('');
  }
  function renderDetail(focusAction){
    const target=el('automation-detail');target.replaceChildren();
    if(!selected)return;
    const item=items.find(i=>i.name===selected);if(!item){selected=null;return;}
    target.append(ui.node('h3',item.name));
    if(item.description)ui.markdown(target,item.description);
    const hideSubmitReason=scope==='jobs'&&!toolReady('orbit_pipeline_invoke')&&item.run_available===true;
    for(const [title,value] of [['Target',item.target],['Schedule',schedule(item.schedule)],['Next evaluation',scope==='jobs'?null:item.next_due&&item.state==='scheduled'?ui.time(item.next_due):item.state?ui.label(item.state):null],['Deduplication',item.dedupe?ui.label(item.dedupe):null],['Paused on this host',item.paused_at?ui.time(item.paused_at):null],['Last fire',item.last_fire],['Parallel runs',item.max_active_runs],['Steps',item.steps],['Availability',hideSubmitReason?null:item.skip_reason||item.run_reason]]){
      if(value!=null)ui.field(target,title,value);
    }
    if(item.last_run?.run_id){
      const link=ui.node('button',`Last run · ${ui.label(item.last_run.state)} · ${ui.time(item.last_run.at)}`,'text-button');
      link.type='button';link.addEventListener('click',()=>open('run',item.last_run.run_id));target.append(link);
    }
    const actions=ui.node('div',null,'automation-actions');
    if(item.toggle_available===true&&toolReady(writeTool[scope]))actions.append(button(item.enabled?'Disable definition':'Enable definition',()=>void act('toggle',item)));
    if(confirmation && (confirmation.name!==item.name||confirmation.signature!==JSON.stringify(item))) {
      confirmation=null;feedback('Definition changed. Review it before confirming an action.');
    }
    if(confirmation){
      const action=confirmation.action;
      const box=ui.node('div',null,'action-confirmation');
      box.append(ui.node('p',action==='mint'?'Mint one task now? This ignores the schedule, enabled flag and dedupe policy. The new task is not dispatched.':`Submit ${item.name} now using its default input? This starts or queues a workflow on the selected host.`));
      box.append(button(action==='mint'?'Mint one task':'Submit job',()=>void act(action,item),`confirm-${action}`),button('Cancel',()=>{confirmation=null;renderDetail(action);}));
      actions.replaceChildren(box);
    }else for(const action of ['mint','run'])if(item[`${action}_available`]===true&&toolReady(action==='run'?'orbit_pipeline_invoke':writeTool[scope])){
      actions.append(button(action==='mint'?'Mint task…':'Run job…',()=>{
        confirmation={action,name:item.name,signature:JSON.stringify(item)};renderDetail(`confirm-${action}`);
      },action));
    }
    target.append(actions);
    if(focusAction){
      const focused=[...target.querySelectorAll('button')].find(button=>button.dataset.automationAction===focusAction&&!button.disabled);
      focused?.focus();
    }
  }
  function render(data,focusName=document.activeElement?.dataset?.automationName){
    items=data.items;
    const list=el('automation-list');list.replaceChildren();
    for(const item of items){
      const row=ui.node('button',null,'entity-row');row.type='button';row.dataset.automationName=item.name;
      row.setAttribute('aria-expanded',String(selected===item.name));row.setAttribute('aria-controls','automation-detail');
      row.append(ui.node('div',item.name,'entity-title'));
      const meta=ui.node('div',null,'entity-meta');meta.append(ui.badge(item.state|| (item.enabled?'enabled':'disabled')),ui.node('span',scope==='jobs'?`${item.steps} steps · ${item.max_active_runs} parallel`:schedule(item.schedule)));
      row.append(meta);if(item.target)row.append(ui.node('span',item.target,'entity-time'));
      row.addEventListener('click',()=>{selected=selected===item.name?null:item.name;confirmation=null;render(data,item.name);});list.append(row);
      if(focusName===item.name)row.focus();
    }
    if(!items.length)list.append(ui.node('p',`No ${scopes[scope][0].toLowerCase()} in this workspace.`,'empty-state'));
    next=Number.isInteger(data.pagination?.next_offset)?data.pagination.next_offset:null;
    el('automation-previous').disabled=offset===0;el('automation-next').disabled=next==null;
    el('automation-page').textContent=`${items.length?offset+1:0}–${offset+items.length} of ${data.total}`;
    el('automation-notes').textContent=[data.observation,...(data.notes||[])].filter(Boolean).join('\n');
    renderDetail();
  }
  async function refresh(){
    const workspace=current(), expectedScope=scope, g=++revision;
    fresh=false;renderDetail();
    const readName=scope==='jobs'?'orbit_run:list':writeTool[scope];
    if(!toolReady(readName)){
      if(g!==revision||workspace!==current()||expectedScope!==scope)return;
      showGap(gapMessage(scope==='jobs'?'jobs-read':scope));
      return true;
    }
    try{
      const data=scope==='routines'
        ?await tool('orbit_routine_control',{workspace,action:'list',offset,limit:25})
        :scope==='auto_tasks'
          ?await tool('orbit_auto_task',{action:'list',workspace,view:'bounded',offset,limit:25})
          :(await tool('orbit_run',{action:'list',workspace,view:'bounded',include_catalog:true,offset,limit:25})).catalog;
      if(g!==revision||workspace!==current()||expectedScope!==scope)return;
      if(data.schema_version!==1||data.workspace!==workspace||data.scope!==scope||!Array.isArray(data.items)||data.controls_authorized!==true)throw new Error('Incompatible automation projection');
      fresh=true;render(data);
      const note=scope==='jobs'&&!toolReady('orbit_pipeline_invoke')?gapMessage('jobs-write'):'';
      feedback(uncertain.get(key())||note);
      return true;
    }catch(error){
      if(g!==revision||workspace!==current())return;
      fresh=false;renderDetail();feedback(`Automation unavailable. ${error.message} Refresh or choose another workspace.`);
      return false;
    }
  }
  async function act(action,item){
    if(!fresh||busy||uncertain.has(key())||!items.includes(item))return;
    const writeName=action==='run'?'orbit_pipeline_invoke':writeTool[scope];
    if(!toolReady(writeName)){
      confirmation=null;
      feedback(action==='run'?gapMessage('jobs-write'):gapMessage(scope));
      renderDetail();
      return;
    }
    const workspace=current(), scopeAtStart=scope, g=revision, uncertainKey=key();
    const args={workspace,action,kind:scopes[scope][1],name:item.name};
    if(action==='toggle'){
      args.expected_enabled=item.enabled;args.enabled=!item.enabled;
      if(scope==='routines')args.target=item.target;
    }
    if(action==='mint')args.acknowledge_unconditional=true;
    confirmation=null;busy=true;renderDetail();feedback('Applying action…');
    try{
      let name,arguments_={...args};
      if(args.kind==='routine'){
        name='orbit_routine_control';delete arguments_.kind;
      }else if(args.kind==='auto_task'){
        name='orbit_auto_task';delete arguments_.kind;arguments_.action=args.action==='toggle'?'update':'mint';
      }else{
        name='orbit_pipeline_invoke';arguments_={workspace:args.workspace,job_name:args.name,default_input:true};
      }
      const result=await tool(name,arguments_);
      if(result.schema_version!==1||result.workspace!==workspace||result.name!==item.name||result.action!==action||result.kind!==args.kind||(action==='toggle'&&result.enabled!==args.enabled)||(action==='mint'&&typeof result.task_id!=='string')||(action==='run'&&(typeof result.run_id!=='string'||!['queued','submitted'].includes(result.state))))throw new Error('Unrecognized action receipt');
      if(g===revision&&workspace===current()&&scopeAtStart===scope){
        const refreshedRevision=revision+1;await refresh();if(refreshedRevision!==revision||workspace!==current()||scopeAtStart!==scope)return;
        const warningLines=action==='run'&&typeof result.warning==='string'?result.warning.split('\n').filter(Boolean).map(line=>`Warning: ${line}`):[];
        feedback(action==='toggle'?`${item.name} ${result.enabled?'enabled':'disabled'}.`:action==='mint'?`Created ${result.task_id}. No delivery was started.`:[`${result.run_id} ${result.state}.`,...warningLines].join('\n'));
        if(result.task_id)open('task',result.task_id);
        if(result.run_id)open('run',result.run_id);
      }
    }catch(error){
      const message=`${item.name}: outcome unknown. ${error.message} Inspect the definition, Tasks or Runs before another action. Writes on this panel are disabled until it is reopened.`;
      uncertain.set(uncertainKey,message);
      if(g===revision&&workspace===current()){fresh=false;feedback(message);}
    }finally{busy=false;renderDetail();}
  }
  for(const name of Object.keys(scopes))el(`automation-${name}`).addEventListener('click',()=>{
    scope=name;reset();for(const other of Object.keys(scopes))el(`automation-${other}`).setAttribute('aria-pressed',String(other===scope));void refresh();
  });
  el('automation-previous').addEventListener('click',()=>{offset=Math.max(0,offset-25);selected=null;void refresh();});
  el('automation-next').addEventListener('click',()=>{if(next!=null){offset=next;selected=null;void refresh();}});
  el('automation-refresh').addEventListener('click',()=>void refresh());
  return {refresh,reset,stale(){fresh=false;renderDetail();}};
};
