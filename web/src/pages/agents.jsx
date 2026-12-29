// 智能体：把「子 Agent」与「工作流」合并为一个一级入口的两个 tab（/agents?tab=roles|workflows）。
import { For, Show } from 'solid-js';
import { Icon } from '../components/icons.jsx';
import { PageHead } from '../components/ui.jsx';
import { SubAgentsView } from './capabilities.jsx';
import { WorkflowsView } from './workflows.jsx';

const AGENT_TABS = [
  { key: 'roles', label: '子 Agent', icon: 'Bot', hint: '角色指令 / 执行器 / 模型' },
  { key: 'workflows', label: '工作流', icon: 'Workflow', hint: '阶段流程 / 门禁 / 自动识别规则' },
];

export function AgentsView(props) {
  const tab = () => (props.initialTab === 'workflows' ? 'workflows' : 'roles');
  const go = (key) => { if (tab() !== key) props.navigate?.(`/agents?tab=${key}`); };
  return (
    <div class="view agents-view">
      <PageHead eyebrow="资源" title="智能体" desc="统一管理子 Agent 与工作流：角色的指令、执行器与模型，以及各类工作的阶段流程与门禁。" />
      <div class="tabs cap-tabs agents-tabs" role="tablist" aria-label="智能体分类">
        <For each={AGENT_TABS}>
          {(t) => (
            <button type="button" role="tab" aria-selected={tab() === t.key} data-agent-tab={t.key}
              class={`tab cap-tab ${tab() === t.key ? 'is-on' : ''}`} onClick={() => go(t.key)} title={t.hint}>
              <Icon name={t.icon} size={15} /> {t.label}
            </button>
          )}
        </For>
      </div>
      <Show when={tab() === 'roles'}>
        <SubAgentsView tick={props.tick} groupEpoch={props.groupEpoch} navigate={props.navigate} toast={props.toast} activeGroup={props.activeGroup} embedded />
      </Show>
      <Show when={tab() === 'workflows'}>
        <WorkflowsView groupEpoch={props.groupEpoch} navigate={props.navigate} toast={props.toast} embedded />
      </Show>
    </div>
  );
}
