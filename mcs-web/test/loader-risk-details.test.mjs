import test from 'node:test';
import assert from 'node:assert/strict';
import { loaderRiskDetails } from '../src/components/workspace/loaderRiskDetails.ts';

test('batch loader warning separates installed facts and groups equal candidate requirements', () => {
  const line = (file, range) => `${file}.jar: 待安装模组: 缺少语言 Loader javafml 的实际版本或约束不可判定，无法验证 ${range}`;
  const installed = '实际版本未知或约束不可判定：3 项不同约束，影响 2 个文件。';
  const result = loaderRiskDetails([`${line('jei','[4,)')}\njei.jar: 已安装语言 Loader ${installed}\n${line('mezz_config','[4,)')}`, line('jei','[4,)'), line('another','[4,6)'), '其他诊断格式']);
  assert.deepEqual(result, {candidates:[{label:'javafml：4 或更高版本',files:['jei.jar','mezz_config.jar']},{label:'javafml：[4,6)',files:['another.jar']}],installed:[installed],other:['其他诊断格式']});
});
